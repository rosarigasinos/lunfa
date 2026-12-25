//! Plays a video while it downloads (#238): the encrypted file is checked chunk by chunk
//! against the sender's incremental MAC, and only checked bytes are decrypted and handed
//! to the player.
//!
//! - Signal encrypts an attachment as `IV || AES-256-CBC(padded plaintext) || HMAC`,
//!   with the attachment key split into an AES key and a MAC key. The incremental MAC
//!   is a list of HMAC-SHA256 values, under the MAC key, over the whole encrypted file:
//!   one at each `chunkSize` boundary (each covering everything before it, not just its
//!   chunk), and one more over all of it at the end. This follows libsignal's
//!   `rust/protocol/src/incremental_mac.rs` (`Incremental`, `Validating`) and Signal
//!   Desktop's `ts/AttachmentCrypto.node.ts` (`decryptAttachmentV2`: `ValidatingPassThrough`
//!   over the ciphertext with `macKey`).
//! - A byte is handed over only once the chunk it is in has matched, and it can't be the
//!   trailing HMAC (it is more than 32 bytes from the end of what has arrived). The last
//!   part of the file goes out only after the last MAC, the file's HMAC and its digest
//!   (or plaintext hash) all match.
//! - The padding past the attachment's size is never handed over.

use std::collections::VecDeque;

use aes::cipher::{BlockModeDecrypt as _, KeyIvInit as _};
use hmac::{KeyInit as _, Mac as _};
use sha2::{Digest as _, Sha256};

type Aes256CbcDec = cbc::Decryptor<aes::Aes256>;
type HmacSha256 = hmac::Hmac<Sha256>;

const IV_BYTES: usize = 16;
const MAC_BYTES: usize = 32;
const BLOCK_BYTES: usize = 16;

/// Why a streamed video stopped. Carries no video content.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub(crate) enum StreamError {
    /// The pointer's incremental MAC or chunk size can't be used.
    #[error("the video's piece-by-piece check is malformed")]
    Malformed,
    /// A chunk, the file's HMAC, or its digest didn't match.
    #[error("the video does not match its checksum")]
    Mismatch,
    /// The file ended too soon, or isn't whole AES blocks.
    #[error("the video's download is cut short")]
    Short,
}

/// libsignal's `Validating`: checks the running HMAC at each chunk boundary.
struct ChunkMacs {
    mac: HmacSha256,
    chunk: usize,
    /// Bytes left in the current chunk.
    unused: usize,
    /// MACs still to match, in order. The last one is for the whole file.
    expected: VecDeque<[u8; MAC_BYTES]>,
}

impl ChunkMacs {
    fn new(key: &[u8], chunk: usize, macs: &[u8]) -> Result<Self, StreamError> {
        let (whole, rest) = macs.as_chunks::<MAC_BYTES>();
        if chunk == 0 || whole.is_empty() || !rest.is_empty() {
            return Err(StreamError::Malformed);
        }
        Ok(Self {
            mac: HmacSha256::new_from_slice(key).map_err(|_| StreamError::Malformed)?,
            chunk,
            unused: chunk,
            expected: whole.iter().copied().collect(),
        })
    }

    /// Takes the next bytes; answers how many bytes this call's whole chunks checked.
    fn update(&mut self, mut bytes: &[u8]) -> Result<usize, StreamError> {
        let mut checked = 0_usize;
        while !bytes.is_empty() {
            let (now, later) = bytes.split_at(bytes.len().min(self.unused));
            self.mac.update(now);
            self.unused -= now.len();
            bytes = later;
            if self.unused == 0 {
                self.unused = self.chunk;
                // Only a chunk's own MAC may stay: there must be one left for the end.
                let expected = self
                    .expected
                    .pop_front()
                    .filter(|_| !self.expected.is_empty())
                    .ok_or(StreamError::Mismatch)?;
                self.mac
                    .clone()
                    .verify_slice(&expected)
                    .map_err(|_| StreamError::Mismatch)?;
                checked = checked.saturating_add(self.chunk);
            }
        }
        Ok(checked)
    }

    /// The MAC over everything: it must be the one MAC left.
    fn finish(&self) -> Result<(), StreamError> {
        match self.expected.as_slices() {
            ([last], []) | ([], [last]) => self
                .mac
                .clone()
                .verify_slice(last)
                .map_err(|_| StreamError::Mismatch),
            _ => Err(StreamError::Mismatch),
        }
    }
}

/// Checks and decrypts an attachment as its encrypted bytes arrive.
pub(crate) struct Opener {
    chunks: ChunkMacs,
    /// The file's own HMAC, over the IV and the ciphertext.
    mac: HmacSha256,
    /// Bytes [`Self::mac`] has taken.
    maced: usize,
    /// The digest over the whole encrypted file, when the pointer has one.
    digest: Option<(Sha256, Vec<u8>)>,
    /// The hash of the plaintext, when the pointer has one (imported history).
    plaintext_hash: Option<(Sha256, Vec<u8>)>,
    aes_key: [u8; 32],
    cipher: Option<Aes256CbcDec>,
    /// The encrypted bytes from [`Self::base`] on: older ones are dropped once the HMAC
    /// and the decryption have taken them.
    encrypted: Vec<u8>,
    /// The file offset of `encrypted`'s first byte.
    base: usize,
    /// Encrypted bytes received in all.
    received: usize,
    /// Encrypted bytes whole chunks have checked.
    checked: usize,
    /// Encrypted bytes decrypted so far.
    decrypted: usize,
    /// The plaintext's size: the rest is padding.
    size: usize,
    /// Plain bytes handed over.
    handed: usize,
    /// The most encrypted bytes taken.
    limit: usize,
}

impl Opener {
    /// For an attachment of `size` plain bytes under `key` (AES key, then MAC key), with
    /// the sender's `incremental_mac` and `chunk_size`, checked at the end against
    /// `digest` or `plaintext_hash` (one is needed).
    pub(crate) fn new(
        key: &[u8; 64],
        size: usize,
        chunk_size: usize,
        incremental_mac: &[u8],
        digest: Option<&[u8]>,
        plaintext_hash: Option<&[u8]>,
    ) -> Result<Self, StreamError> {
        let (aes_key, mac_key) = key.split_at(32);
        if digest.is_none() && plaintext_hash.is_none() {
            return Err(StreamError::Malformed);
        }
        let mut aes = [0_u8; 32];
        aes.copy_from_slice(aes_key);
        Ok(Self {
            chunks: ChunkMacs::new(mac_key, chunk_size, incremental_mac)?,
            mac: HmacSha256::new_from_slice(mac_key).map_err(|_| StreamError::Malformed)?,
            maced: 0,
            digest: digest.map(|d| (Sha256::new(), d.to_vec())),
            plaintext_hash: plaintext_hash.map(|h| (Sha256::new(), h.to_vec())),
            aes_key: aes,
            cipher: None,
            encrypted: Vec::new(),
            base: 0,
            received: 0,
            checked: 0,
            decrypted: IV_BYTES,
            size,
            handed: 0,
            // As for a whole download: padding, the IV, a block and the MAC on top.
            limit: size.saturating_add(size / 8).saturating_add(4096),
        })
    }

    /// Takes the next encrypted bytes, and answers the plain bytes they let through.
    pub(crate) fn update(&mut self, bytes: &[u8]) -> Result<Vec<u8>, StreamError> {
        if self.received.saturating_add(bytes.len()) > self.limit {
            return Err(StreamError::Mismatch);
        }
        self.encrypted.extend_from_slice(bytes);
        self.received = self.received.saturating_add(bytes.len());
        if let Some((digest, _)) = &mut self.digest {
            digest.update(bytes);
        }
        let checked = self.chunks.update(bytes)?;
        self.checked = self.checked.saturating_add(checked);
        // Never the trailing HMAC: anything 32 bytes from the end may be it.
        let not_mac = self.received.saturating_sub(MAC_BYTES);
        self.take_mac(not_mac);
        let plain = self.decrypt_to(self.checked.min(not_mac))?;
        self.drop_used();
        Ok(plain)
    }

    /// Forgets encrypted bytes both the HMAC and the decryption have taken (the IV stays
    /// until the decryption has started).
    fn drop_used(&mut self) {
        if self.cipher.is_none() {
            return;
        }
        let used = self.maced.min(self.decrypted);
        if used > self.base {
            self.encrypted.drain(..used - self.base);
            self.base = used;
        }
    }

    /// Encrypted bytes `from..to` (file offsets), if still kept.
    fn kept(&self, from: usize, to: usize) -> Option<&[u8]> {
        self.encrypted
            .get(from.checked_sub(self.base)?..to.checked_sub(self.base)?)
    }

    /// The download ended: checks the last chunk, the HMAC and the digest, and answers
    /// the rest of the plain bytes.
    pub(crate) fn finish(mut self) -> Result<Vec<u8>, StreamError> {
        let len = self.received;
        let body = len
            .checked_sub(IV_BYTES + MAC_BYTES)
            .filter(|b| *b >= BLOCK_BYTES && b.is_multiple_of(BLOCK_BYTES))
            .ok_or(StreamError::Short)?;
        self.chunks.finish()?;
        self.take_mac(IV_BYTES + body);
        let theirs = self.kept(IV_BYTES + body, len).unwrap_or_default();
        self.mac
            .clone()
            .verify_slice(theirs)
            .map_err(|_| StreamError::Mismatch)?;
        if let Some((digest, expected)) = self.digest.take()
            && digest.finalize().as_slice() != expected.as_slice()
        {
            return Err(StreamError::Mismatch);
        }
        let mut rest = self.decrypt_to(IV_BYTES + body)?;
        if self.handed != self.size {
            return Err(StreamError::Short);
        }
        if let Some((hash, expected)) = self.plaintext_hash.take()
            && hash.finalize().as_slice() != expected.as_slice()
        {
            rest.clear();
            return Err(StreamError::Mismatch);
        }
        Ok(rest)
    }

    fn take_mac(&mut self, to: usize) {
        if to > self.maced {
            let bytes = self.kept(self.maced, to).unwrap_or_default().to_vec();
            self.mac.update(&bytes);
            self.maced = to;
        }
    }

    /// Decrypts whole blocks up to encrypted offset `to`, and answers the plain bytes
    /// within the attachment's size.
    fn decrypt_to(&mut self, to: usize) -> Result<Vec<u8>, StreamError> {
        if to < IV_BYTES + BLOCK_BYTES {
            return Ok(Vec::new());
        }
        let to = IV_BYTES + (to - IV_BYTES) / BLOCK_BYTES * BLOCK_BYTES;
        if to <= self.decrypted {
            return Ok(Vec::new());
        }
        if self.cipher.is_none() {
            let iv = self.kept(0, IV_BYTES).ok_or(StreamError::Short)?;
            self.cipher = Some(
                Aes256CbcDec::new_from_slices(&self.aes_key, iv)
                    .map_err(|_| StreamError::Malformed)?,
            );
        }
        let mut plain = self
            .kept(self.decrypted, to)
            .ok_or(StreamError::Short)?
            .to_vec();
        if let Some(cipher) = &mut self.cipher {
            for block in plain.as_chunks_mut::<BLOCK_BYTES>().0 {
                cipher.decrypt_block(block.into());
            }
        }
        self.decrypted = to;
        let room = self.size.saturating_sub(self.handed);
        plain.truncate(room);
        self.handed = self.handed.saturating_add(plain.len());
        if let Some((hash, _)) = &mut self.plaintext_hash {
            hash.update(&plain);
        }
        Ok(plain)
    }
}

#[cfg(test)]
mod tests {
    use aes::cipher::BlockModeEncrypt as _;

    use super::*;

    type Aes256CbcEnc = cbc::Encryptor<aes::Aes256>;

    /// An attachment as Signal sends it, with its incremental MAC (libsignal's
    /// `Incremental`) and digest.
    struct Sent {
        key: [u8; 64],
        encrypted: Vec<u8>,
        macs: Vec<u8>,
        digest: Vec<u8>,
        plain: Vec<u8>,
    }

    fn sent(plain: &[u8], chunk: usize) -> Sent {
        let mut key = [0_u8; 64];
        for (i, b) in key.iter_mut().enumerate() {
            *b = u8::try_from(i).unwrap().wrapping_mul(7);
        }
        let iv = [9_u8; 16];
        // PKCS#7, plus a little of Signal's padding past the size.
        let mut padded = plain.to_vec();
        padded.extend_from_slice(&[0; 40]);
        let pad = 16 - padded.len() % 16;
        padded.extend(std::iter::repeat_n(u8::try_from(pad).unwrap(), pad));
        let mut cipher = Aes256CbcEnc::new_from_slices(&key[..32], &iv).unwrap();
        for block in padded.as_chunks_mut::<16>().0 {
            cipher.encrypt_block(block.into());
        }
        let mut encrypted = iv.to_vec();
        encrypted.extend_from_slice(&padded);
        let mut mac = HmacSha256::new_from_slice(&key[32..]).unwrap();
        mac.update(&encrypted);
        encrypted.extend_from_slice(&mac.finalize().into_bytes());

        let mut running = HmacSha256::new_from_slice(&key[32..]).unwrap();
        let mut macs = Vec::new();
        for piece in encrypted.chunks(chunk) {
            running.update(piece);
            if piece.len() == chunk {
                macs.extend_from_slice(&running.clone().finalize().into_bytes());
            }
        }
        macs.extend_from_slice(&running.finalize().into_bytes());
        Sent {
            key,
            digest: Sha256::digest(&encrypted).to_vec(),
            encrypted,
            macs,
            plain: plain.to_vec(),
        }
    }

    fn opener(s: &Sent, chunk: usize) -> Opener {
        Opener::new(&s.key, s.plain.len(), chunk, &s.macs, Some(&s.digest), None).unwrap()
    }

    /// Feeds `s` in `step`-byte pieces; answers what came out after each piece and at
    /// the end.
    fn play(s: &Sent, chunk: usize, step: usize) -> (Vec<Vec<u8>>, Result<Vec<u8>, StreamError>) {
        let mut o = opener(s, chunk);
        let mut outs = Vec::new();
        for piece in s.encrypted.chunks(step) {
            match o.update(piece) {
                Ok(out) => outs.push(out),
                Err(err) => return (outs, Err(err)),
            }
        }
        (outs, o.finish())
    }

    #[test]
    fn checked_bytes_come_out_while_the_file_arrives() {
        let plain: Vec<u8> = (0..=250_u8).cycle().take(20_000).collect();
        for (chunk, step) in [(1024, 100), (1024, 1024), (4096, 5000), (777, 1)] {
            let s = sent(&plain, chunk);
            let (outs, last) = play(&s, chunk, step);
            let mut all: Vec<u8> = outs.concat();
            let early = all.len();
            all.extend(last.unwrap());
            assert_eq!(all, plain, "chunk {chunk} step {step}");
            assert!(
                early > plain.len() / 2,
                "most of it before the end: {early}"
            );
        }
        // A file that ends right on a chunk boundary.
        let s = sent(&plain, 16);
        assert_eq!(s.encrypted.len() % 16, 0);
        let (outs, last) = play(&s, 16, 333);
        assert_eq!([outs.concat(), last.unwrap()].concat(), plain);
    }

    #[test]
    fn only_bytes_not_yet_used_are_kept() {
        let plain = vec![3_u8; 200_000];
        let s = sent(&plain, 4096);
        let mut o = opener(&s, 4096);
        let mut most = 0;
        for piece in s.encrypted.chunks(1000) {
            o.update(piece).unwrap();
            most = most.max(o.encrypted.len());
        }
        assert!(most < 2 * 4096 + 1000, "kept {most} bytes");
        assert_eq!(o.finish().unwrap().len(), plain.len() - o_handed_before(&s));
    }

    /// Plain bytes handed over before the end, for `s` fed in 1000-byte pieces.
    fn o_handed_before(s: &Sent) -> usize {
        let mut o = opener(s, 4096);
        s.encrypted
            .chunks(1000)
            .map(|piece| o.update(piece).unwrap().len())
            .sum()
    }

    #[test]
    fn a_tampered_chunk_stops_before_any_of_it_comes_out() {
        let plain = vec![42_u8; 10_000];
        let chunk = 1024;
        let mut s = sent(&plain, chunk);
        // A byte in the third chunk.
        s.encrypted[2 * chunk + 10] ^= 1;
        let (outs, last) = play(&s, chunk, 512);
        assert_eq!(last, Err(StreamError::Mismatch));
        let out = outs.concat();
        assert!(out.len() <= 2 * chunk - IV_BYTES, "{}", out.len());
        assert!(out.iter().all(|b| *b == 42), "only checked bytes");
    }

    #[test]
    fn the_end_is_held_until_the_whole_file_matches() {
        let plain = vec![5_u8; 3000];
        let chunk = 1024;
        // The tail of the last, partial chunk is tampered with: nothing past the last
        // whole chunk comes out.
        let mut s = sent(&plain, chunk);
        let at = s.encrypted.len() - 40;
        s.encrypted[at] ^= 1;
        let (outs, last) = play(&s, chunk, 100);
        assert_eq!(last, Err(StreamError::Mismatch));
        assert!(outs.concat().len() <= 2 * chunk);
        // A wrong digest.
        let mut s = sent(&plain, chunk);
        s.digest[0] ^= 1;
        assert_eq!(play(&s, chunk, 100).1, Err(StreamError::Mismatch));
        // Cut short.
        let mut s = sent(&plain, chunk);
        s.encrypted.truncate(s.encrypted.len() - 1);
        assert!(play(&s, chunk, 100).1.is_err());
        // More bytes than the file should have.
        let s = sent(&plain, chunk);
        let mut o = opener(&s, chunk);
        assert_eq!(o.update(&vec![0; 10_000]), Err(StreamError::Mismatch));
    }

    #[test]
    fn a_plaintext_hash_checks_imported_videos() {
        let plain = vec![1_u8; 5000];
        let s = sent(&plain, 1024);
        let hash = Sha256::digest(&plain).to_vec();
        let mut o = Opener::new(&s.key, plain.len(), 1024, &s.macs, None, Some(&hash)).unwrap();
        let mut out = o.update(&s.encrypted).unwrap();
        out.extend(o.finish().unwrap());
        assert_eq!(out, plain);
        let wrong = vec![0_u8; 32];
        let mut o = Opener::new(&s.key, plain.len(), 1024, &s.macs, None, Some(&wrong)).unwrap();
        o.update(&s.encrypted).unwrap();
        assert_eq!(o.finish(), Err(StreamError::Mismatch));
    }

    #[test]
    fn unusable_checks_are_refused() {
        let key = [0_u8; 64];
        let some = Some(&[0_u8; 32][..]);
        assert!(Opener::new(&key, 10, 0, &[0; 32], some, None).is_err());
        assert!(Opener::new(&key, 10, 64, &[], some, None).is_err());
        assert!(Opener::new(&key, 10, 64, &[0; 31], some, None).is_err());
        assert!(Opener::new(&key, 10, 64, &[0; 32], None, None).is_err());
    }
}
