# Link & Sync: how it works, and the M0 spike

Written 06/12/2026 for task C4, the last open M0 item. Sources, all read at these revisions:

- presage `529da9b` (pinned in the root `Cargo.toml`) and libsignal-service-rs `bd40cb4`.
- libsignal tag v0.108.2, the one libsignal-service uses (`rust/message-backup`, `rust/account-keys`).
- faro `80662a2`: `crates/faro-presage/src/transfer.rs` and `link.rs`, `docs/DECISIONS.md` D164,
  `docs/MANUAL_TESTS.md` (M11).
- Signal-Desktop `c1bd1e3`: `ts/services/backups/`, `ts/textsecure/WebAPI.preload.ts`,
  `ts/textsecure/Provisioner.preload.ts`, `protos/Backups.proto`.

## In short

| Question | Answer |
|---|---|
| Can Lunfa do Link & Sync on presage without a fork? | **Yes.** presage hands out the one-time key; everything else uses public libsignal-service calls. |
| Does it work in practice? | faro does the same and imported 64,624 messages in about 35 s on a real account (its MANUAL_TESTS, 06/11/2026). Lunfa's spike is not live-tested yet. |
| What did the spike build? | `lunfa-cli link --history`: asks for history, waits for the archive, downloads, decrypts and **counts** it. Nothing is imported. |
| What is tested without network? | Key derivation and decryption against libsignal's own vectors, and the parser on a synthetic archive. |
| What is left for Nico? | Decide where imported history lives (below), and run the live test on staging. |

## The flow

1. **Lunfa asks.** The QR code's URL, `sgnl://linkdevice?uuid=…&pub_key=…`, gets
   `capabilities=backup5`. Signal Desktop adds the same (`LinkedDeviceCapabilities.backup5`).
2. **The phone offers.** After scanning, the phone asks "Transfer message history?".
   If the user accepts, the encrypted provisioning message carries a 32-byte
   `ephemeral_backup_key`. It's single use.
3. **The device links** as usual (`PUT /v1/devices/link`).
4. **The phone builds the archive** (a backup in the `Backups.proto` format), encrypts it
   with keys made from the one-time key, and uploads it to Signal's transit CDN.
5. **The device long-polls `GET /v1/devices/transfer_archive?timeout=N`,** with its new
   credentials. Answers:

   | Answer | Meaning |
   |---|---|
   | `204` | Nothing yet: ask again. |
   | `200 {"cdn": 3, "key": "…"}` | The archive is on that CDN under that key. |
   | `200 {"error": "CONTINUE_WITHOUT_UPLOAD"}` | The phone gave up: carry on without history. |
   | `200 {"error": "RELINK_REQUESTED"}` | The phone wants the device to link again. |

   Desktop polls for up to an hour, five minutes per request, plus 15 s leeway.
6. **The device downloads** `attachments/<key>` from that CDN, without authentication,
   checks the HMAC, decrypts, decompresses and imports.

If the user declines on the phone, step 2 carries no key, and steps 4 to 6 don't happen.

## What presage gives us at `529da9b`

| Need | Where it comes from | How Lunfa does it |
|---|---|---|
| Ask for history | presage gives the caller the provisioning `Url` before it is shown | `transfer::offer_history` adds `backup5` to the query |
| The one-time key | `RegistrationData::ephemeral_backup_key()`, added by presage PR #442 (13/10/2026). Not persisted (`#[serde(skip)]`) | Read from the `Manager` that `link_secondary_device` returns, before it is dropped |
| Credentials for the poll | `Registered::credentials()` is crate-private | Read the device password from presage's serialised `RegistrationData` (as faro does), build a `PushService` |
| The poll | `PushService::request` (public) | `transfer::wait_for_archive` |
| The download | `PushService::get_attachment` with a `CdnKey` pointer | `transfer::download`, capped at 2 GiB |
| HMAC + AES-CBC | `attachment_cipher::decrypt_in_place`: same layout (IV, ciphertext, HMAC over both; key = AES then HMAC) | `archive::decrypt` |
| Backup id | `libsignal_account_keys::BackupKey::derive_backup_id` | `ArchiveKeys::derive` |
| HKDF, gzip, protobuf | not in presage | `hkdf`, `sha2`, `prost` (versions already in the lock), plus `flate2` (new) |

presage itself never polls, downloads or parses the archive. That code lives in
`lunfa-presage`, the only crate allowed to know Signal.

## What needs a patch

**Nothing, for the spike.** Three small upstream changes would make it cleaner. None is
needed to ship; each is a candidate for a presage PR (SPEC.md, D2, "Give back").

| Change | Why | Today's workaround |
|---|---|---|
| presage: a public `Manager<_, Registered>::credentials()`, or a `transfer_archive()` helper | Reading the password from serde output depends on presage serialising it under the name `password`. If presage changes that, the poll fails with "could not read this device's credentials". | serde round trip (`transfer::Pending::from_linked`) |
| presage: let the caller add link capabilities | Editing the URL works, but it's a contract nobody wrote down. | `offer_history` on the URL |
| presage: our own user agent (already known, D2) | presage sends `presage-rs-<version>`. | The transfer requests send `lunfa/<version>` through their own `PushService`. |

No fork repo was created. If one is needed later, it goes under `gilgamezh/` with
`[patch]`, as D2 says.

## How faro does it

faro is the reference: same backend, same constraints, already working.

| Step | faro (`transfer.rs`, 2,604 lines) | Lunfa spike |
|---|---|---|
| Ask for history | `link::with_backup_capability` appends `capabilities=backup5` | Same, but merges with an existing `capabilities` value |
| Credentials | serde round trip of `RegistrationData` | Same |
| Poll | 65 s per request, no `?timeout`, 5 min in all | `?timeout=55` (under libsignal-service's 65 s read timeout), 30 min in all, like Desktop's long wait |
| Download | `get_attachment`, whole file in memory | Streamed to disk, with a 2 GiB cap and a 30 min limit |
| Keys | HKDF as libsignal, tested against libsignal's key vector | Same, tested against both libsignal key vectors and two encrypted files |
| Header | Skips `SBACKUP\x01` + metadata if present | Same, with libsignal's 16 KiB bound |
| Decompress | Whole stream into memory, 512 MiB cap | Streamed frame by frame, 16 GiB cap; only the encrypted file is held in memory |
| Decode | Lenient prost subset of `Backups.proto`, with content | Lenient prost subset, **without content**: only kinds and ids are decoded |
| Import | Contacts, groups, profile keys and identity keys into presage's store; messages, reactions, read state, pins and mutes into its own `faro.db` | None: counts only |
| Skip | Ctrl-C while waiting keeps the device linked | The core stops the transfer when the CLI exits; the device stays linked |

faro also chose not to use libsignal's `libsignal-message-backup` validator: it rejects
unknown fields and new enum values, and phones add those often. Lunfa follows that.

## The archive format and its crypto

From libsignal `rust/message-backup` (`src/frame.rs`, `src/key.rs`,
`src/frame/forward_secrecy.rs`) and Desktop's `getMessageBackupKey`.

```
[ "SBACKUP\x01" | varint length | MetadataPb ]   only in forward-secrecy backups
IV (16) | AES-256-CBC, PKCS#7 ( gzip ( zero padding ignored ) ) | HMAC-SHA256 (32)
gzip contents: varint length | BackupInfo, then varint length | Frame, repeated
```

- **Keys.** `backup_id = BackupKey(k).derive_backup_id(aci)` (16 bytes).
  `HKDF-SHA256(ikm = k, salt = none, info = "20241007_SIGNAL_BACKUP_ENCRYPT_MESSAGE_BACKUP:" || backup_id)`
  gives 64 bytes: the HMAC key, then the AES key.
  - For Link & Sync, `k` is the one-time `ephemeral_backup_key` and there is no salt.
  - Remote and on-device backups use the backup key from the account entropy pool, and
    newer ones a forward-secrecy token as the salt, with the label `20250708_…`.
    Lunfa's `ArchiveKeys::derive` takes the token too, so the on-device importer
    (M3) can reuse it.
- **HMAC** covers the IV and the ciphertext, not the header.
- **Padding.** Phones append zeros after the gzip stream before encrypting
  (libsignal `src/padding.rs`). The reader stops after one gzip member.
- **Frames.** The first is `BackupInfo` (version, backup time). Then `AccountData`
  first, recipients before the chats that use them, chats before their items, and
  items in global display order. Lunfa's counter relies on that order to find items
  whose chat is missing (should be zero).
- **What Link & Sync puts in** (Desktop's `getBackupContentPolicy`):
  - every disappearing message, even short timers (normal backups leave those out);
  - view-once attachments (normal backups leave them out);
  - attachments as pointers to the CDN, not bytes.
  Signal's blog says that means all text plus 45 days of media.

  **This matters for storage:** imported history holds disappearing and view-once
  content that must expire and stay out of reach of the MCP server, exactly like live
  messages (SPEC.md, MCP rules).

### Test vectors

| Vector | Source | Test |
|---|---|---|
| Key derivation, with and without forward secrecy | libsignal `src/key.rs` (`FAKE_MESSAGE_BACKUP_KEY`, `…_LEGACY`) | `keys_match_libsignals_vectors` |
| An encrypted archive in the Link & Sync layout (no header) | libsignal `tests/res/test-cases/valid-encrypted/legacy-account.binproto.encrypted` | `libsignals_legacy_archive_decrypts_and_counts` |
| An encrypted archive with the `SBACKUP` header | `…/new-account.binproto.encrypted` | `libsignals_forward_secrecy_archive_skips_its_header` |

The two files are copied into `crates/lunfa-presage/testdata/backup/` with their source
listing and a README. They hold fake data only. There is no public vector made with a
real `ephemeral_backup_key`; the legacy file uses the same derivation with a different
input key, which is all the key's origin changes.

## The spike

| Piece | Where |
|---|---|
| Keys, decryption, lenient frame counter | `crates/lunfa-presage/src/archive.rs` |
| Asking, polling, downloading | `crates/lunfa-presage/src/transfer.rs` |
| Opt-in on the backend | `PresageBackend::with_history_transfer(report)` |
| The CLI option | `lunfa-cli link --history` |

- **No contract change.** No command, event or `Backend` trait method changed; the
  protocol stays at version 3. The CLI builds the backend with a report channel, and the
  backend sends one `HistoryReport` when the transfer ends. The UI can't ask for history
  yet; that needs a contract PR (M1).
- **The link is not held up.** `link_device` returns as soon as the device is linked (so
  the core's link timeout is unaffected); the transfer runs as a task on the core's
  `LocalSet`, and decryption runs on tokio's blocking pool.
- **Privacy.** The parser decodes only frame kinds, chat ids and item kinds: text,
  names, numbers and keys are skipped by prost unread. A test checks that the summary
  holds none of the synthetic archive's text, username or number. The one-time key and
  the derived keys are wiped on drop (`zeroize`); the CDN key is kept out of `Debug`.
- **Output** (counts only):

  ```
  linked: acc-1
  history: waiting for the phone to upload its archive (up to 30 min)...
  history: read the archive (123456 bytes, Backups.proto version 1); nothing imported yet
    chats: 40 (35 with items)
    messages: 9000 (chat items 9400, edited 12, without a chat 0)
    item kinds: standard_message 8800, sticker_message 150, update_message 400, …
    directions: directionless 400, incoming 5000, outgoing 4000
    recipients: contact 60, group 5, self 1, …
    frames: account 1, chat 40, chat_item 9400, recipient 70, …
  ```

  "Messages" are chat items that aren't chat updates (timer changes, group changes,
  calls).

### Known limits of the spike

- **The key is one-time.** Linking with `--history` uses up the phone's offer. Getting
  history into Lunfa later (M1) means unlinking and linking again.
- **Nothing is stored.** The archive is read in memory and dropped. Nothing decrypted
  touches the disk.
- **Memory.** Since 23/12/2026 the download is streamed straight to the kept file
  (`history-archive.partial`, renamed once complete), reporting progress every MiB.
  The archive is then read from that file in two streamed passes (15/12/2026): the
  HMAC over the whole file first, then decryption, decompression and frames, so
  nothing unauthenticated is used and the archive is never in memory whole. Only when
  the app database isn't open is the download held in memory (up to 2 GiB).
- **Receiving runs alongside.** After linking, the core starts receiving while the
  transfer waits. Desktop doesn't connect until the import is done (it even removes the
  device password during the import, so a failed import means relinking). M1 must
  decide the order, so live messages and imported ones merge cleanly (SPEC.md: identity
  is author plus sent timestamp).
- **A relink request** from the phone is reported, not acted on: the account stays
  linked without history.

## Where imported history should live (open decision, D5)

| | A. presage's store | B. Lunfa's app database (M1) |
|---|---|---|
| What | Turn each chat item into a presage `Content` and `save_message` it into its thread | Import frames into Lunfa's own SQLCipher database: chats, messages with real columns, reactions, attachments, FTS |
| Fit with the format | Poor. presage stores messages as `Content` protobufs keyed by thread and timestamp. Chat updates, edits with revisions, reactions with authors, read state, pins, polls and expiry start times have no place there, or need made-up envelopes | Good. `Backups.proto` is already a database dump; its fields map to columns |
| One importer for every source (SPEC.md) | No: on-device backups (M3) would need the same lossy conversion | Yes: Link & Sync, on-device backups and Lunfa's own backups feed one importer |
| Search | None in presage | FTS5 over everything, as SPEC.md wants |
| Survives presage changes | Tied to presage's schema and `Content` shapes, which change with its bumps | Independent of presage |
| Disappearing and view-once rules | Would need a second enforcement point | Enforced once, in the app database, for imported and live messages alike |
| Available when | Now: the M0 UI reads presage's store already (`src/history.rs`) | After the M1 app database lands |

**Recommendation: B, Lunfa's app database,** with one exception, as faro does it:
contacts' profile keys and identity keys, and groups' master keys and revisions, also go
into presage's store at import time, because presage needs them to send, decrypt and
fetch groups. Messages and everything about them go only to the app database.

What B means in practice:

- Link & Sync import ships with the M1 database, not before. Until then `--history`
  stays a counting spike.
- M1 adds a contract change (a command to accept history at link time, events for its
  progress) in its own PR, with the demo version in `fake.rs`.
- M1 keeps the one-time key in the encrypted app database (`history_import`) and the
  downloaded archive, still encrypted under that key, as `history-archive.enc` next to
  it, until the import commits, so a crash or a quit can resume instead of losing the
  offer (done 15/12/2026; the archive is a file because SQLite caps a blob at 1 GB and
  archives go up to 2 GiB). A transfer that stopped on a network or database error is
  retried at each start, 3 runs at most.

## Live test on Nico's machine (staging)

Linking to production is refused until the keyring lands (M1), so this runs on staging.
It needs a primary device registered on Signal's **staging** servers (a staging build
of Signal Android or iOS), with some chats on it. Use a scratch data directory.

1. Build: `git switch core/c4-link-sync && cargo build`.
2. Link and ask for history:

   ```bash
   LUNFA_DATA_DIR=$(mktemp -d) LUNFA_LOG=lunfa_presage=debug cargo run --locked -p lunfa-cli -- --servers staging link --history --device-name "Lunfa C4 test" 2> c4-link.log
   ```

3. Scan the code on the staging phone (Settings > Linked devices > Link new device) and
   choose to transfer message history.
4. Expect `linked: acc-1`, then the waiting line, then the counts. Compare the number of
   chats with the phone's chat list; the message count should be in the right range.
5. Check the logs hold no message text or phone numbers: search `c4-link.log` for the
   account's number and for a word from a recent message. Expect no hits.
6. Repeat with a fresh data directory and choose **Don't transfer** on the phone. Expect
   `history: the phone sent none (…)` and exit code 0.
7. Optional: with the first data directory, `lunfa-cli --servers staging receive
   --seconds 30` still receives, so the link itself is fine.
8. Unlink "Lunfa C4 test" on the phone afterwards.

If step 4 fails with "failed authentication", the key derivation or the ACI is wrong; if
it fails with "could not read this device's credentials", presage changed how it
serialises `RegistrationData` (see "What needs a patch").
