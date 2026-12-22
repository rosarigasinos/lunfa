# Signal-Desktop: research notes for Lunfa

- Source: `github.com/signalapp/Signal-Desktop` at `c1bd1e308ca5339577d55b7380f183ab3040bdcc`
  (v8.40.0-alpha.1, committed 03/12/2026). Shallow clone in `~/code/Signal-Desktop`.
- Paths are relative to that repo unless a URL is given. Researched 05/12/2026.
- Licence: AGPL-3.0 (Desktop, libsignal, RingRTC). Anything copied from them makes Lunfa AGPL too.

## 1. Architecture

### Stack and processes
- Electron 45.4.1, React 19, Redux, TypeScript. Three native modules do the real work:
  `@signalapp/libsignal-client` 0.108.8, `@signalapp/ringrtc` 2.77.0, `@signalapp/sqlcipher` 4.1.0 (`package.json`).
- The file suffix says where code runs: `.main` (Electron main), `.preload` (renderer with Node),
  `.dom`, `.node`, `.std`, `.sandbox` (`.oxlint/rules/enforceFileSuffix.mjs`).
- Main process (`app/main.main.ts`, 3.6k lines): windows, tray, DB key, SQL pool, `attachment://`, updater.
- The main window's renderer holds nearly all business logic: sockets, crypto, send/receive, queues, groups, calls.
  It runs `sandbox: false`, `contextIsolation: true` (`app/main.main.ts:729-738`); secondary windows are sandboxed.
- Startup loads every conversation into memory (`ts/ConversationController.preload.ts` `#doLoad`), plus
  stories, call history, stickers, folders (`ts/services/allLoaders.preload.ts`).
- Notifications, key rotation and some queues wait until the server queue is drained (`ts/background.preload.ts` `onEmpty`).

### libsignal use
- All crypto goes through libsignal (Rust behind Node bindings): sessions, sealed sender, sender keys,
  PQXDH/Kyber, SPQR, zkgroup, account keys (AEP), usernames, backup format, MP4/WebP sanitisers. 170+ import sites.
- Networking moved into libsignal-net too: chat websockets (`ts/textsecure/SocketManager.preload.ts`), provisioning,
  CDSI (`ts/textsecure/cds/CDSI.node.ts`), key transparency, proxy (`ts/textsecure/preconnect.preload.ts`).
- Protocol stores are TS classes over SQL (`ts/LibSignalStores.node.ts`, `ts/SignalProtocolStore.preload.ts`).
- Plain HTTPS still covers groups (`v2/groups*`), storage service (`v1/storage/*`), attachment upload forms,
  profiles, transfer archive and backups (`ts/textsecure/WebAPI.preload.ts`).
- For Lunfa: use libsignal's Rust crates directly, pinned to a git tag (not on crates.io). Its README says
  "Use outside of Signal is unsupported" and APIs change "without notice". Latest tag v0.109.1 (04/12/2026).

### Storage
- SQLCipher DB at `<userData>/sql/db.sqlite`. Key = 32 random bytes as hex, raw-key pragma.
  WAL, `synchronous=FULL`, foreign keys on (`ts/sql/Server.node.ts:951-1060`).
- Four `worker_threads` in the main process. Worker 0 does every write; reads are spread over the others
  (`ts/sql/main.main.ts`, `WORKER_COUNT = 4`). The renderer reaches them over IPC (`ts/sql/channels.sandbox.ts`).
- ~150 migrations (`ts/sql/migrations/`). Generated schema doc: `DATABASE_SCHEMA.md`. Highlights:
  - `messages`: some indexed columns plus a large `json` blob; generated columns (`expiresAt`, `isStory`).
  - `messages_fts`: FTS5, custom `signal_tokenizer`, body text only. Search is capped at 500 hits
    (100 per chat) (`Server.node.ts`, `searchMessages`).
  - `message_attachments`: one row per attachment, with local key, CDN key, thumbnail and backfill state.
  - Protocol state: `sessions`, `identityKeys`, `preKeys`, `signedPreKeys`, `kyberPreKeys`, `senderKeys`;
    `sendLog*` for resends; `unprocessed` envelope cache; `jobs` for durable queues; `items` key/value.
  - `items` holds the account's root secrets: device password, identity keys, profile key, AEP, master key,
    storage key, backup media root key (`ts/types/StorageKeys.std.ts`). A stolen desktop DB is a stolen account.
- DB key custody (`app/main.main.ts` `getSQLKey`, lines ~1797-1900):
  - The key is wrapped with Electron `safeStorage` (Keychain, DPAPI, libsecret or KWallet) and stored
    as `encryptedKey` in `config.json`.
  - Linux: it records `safeStorageBackend`. If the backend changes it refuses to start and names the
    `--password-store` flag to use. It auto-migrates only KWallet 5↔6 (`ts/util/linuxPasswordStoreMigration.main.ts`).
  - With no keyring (`basic_text`) the key sits in plaintext in `config.json`.
- Attachments are encrypted at rest with a per-file `localKey` in `attachments.noindex/`
  (`ts/AttachmentCrypto.node.ts`, `app/attachments.node.ts`). The UI loads them via `attachment://`, decrypted
  while streaming (`app/attachment_channel.main.ts:608`).

### Receive pipeline (`ts/textsecure/MessageReceiver.preload.ts`)
1. The chat websocket delivers `Envelope`s (`handleRequest`).
2. Decryption runs in batches inside a "zone" (transaction): unseal, then Signal/PreKey/SenderKey decrypt.
3. The new session state and the plaintext are written to `unprocessed` in one commit.
4. Only then does the client send 200 (ACK) to the server (`#decryptAndCacheBatch`). Failed decrypts are kept
   with an `attempts` count.
5. Typed events go out (data, sync, receipt, typing, call, story, edit); `ts/messages/handleDataMessage.preload.ts` saves.
   `ts/messageModifiers/` (reactions, edits, deletes, read syncs, polls, pins) parks events that beat their target.
- Messages are addressed by (author ACI, sent timestamp), not by ID.
- A failed decrypt triggers a retry request. Resends come from the send log (`ts/util/handleRetry.preload.ts`).

### Send pipeline
- Durable job queues in SQL (`ts/jobs/conversationJobQueue.preload.ts`, `ts/jobs/helpers/send*.ts`): retries,
  rate limits, captcha challenge (`ts/challenge.dom.ts`, `signalcaptcha://` scheme).
- 1:1 messages use sealed sender when an access key exists, otherwise authenticated send (`ts/textsecure/OutgoingMessage.preload.ts`).
- Groups use sender keys plus multi-recipient sealed sender with a group-send endorsement token. On 401/404
  they fall back to one send per member (`ts/util/sendToGroup.preload.ts`).
- Every send also produces a "sent" sync transcript for our other devices.
- User agent `Signal-Desktop/<version> <OS>` (`ts/util/getUserAgent.node.ts`); HTTP 499 = "client expired" (`WebAPI.preload.ts:561`).
- Many rules come from remote config (88 keys, `ts/RemoteConfig.std.ts`): delete-for-everyone window,
  attachment size limits, pinned-chat limit, and more.

### Attachments
- Upload: request a form (`v4/attachments/form/upload`), then do a resumable TUS upload (`ts/util/uploads/tusProtocol.node.ts`).
  Files are AES-CBC + HMAC with padding and a digest. Video gets an incremental MAC for streaming.
- Download: a queue in the `attachment_downloads` table (`ts/jobs/AttachmentDownloadManager.preload.ts`) pulls from
  CDNs 0, 2 and 3 (`config/production.json`), then re-encrypts to disk with a local key.
- The CDN deletes transit copies after 45 days. Desktop can ask the phone for missing files ("attachment backfill" sync).

### Linking and sync with the phone
- Provisioning (`ts/textsecure/Provisioner.preload.ts`): open the libsignal provisioning socket, then show a QR code
  `sgnl://linkdevice?uuid&pub_key&capabilities` (`backup5` = link-and-sync). The phone replies with an
  encrypted ProvisionMessage: ACI/PNI identity keys, profile key, AEP/master key, media root key,
  one-time backup key, provisioning code.
- `AccountManager.preload.ts` links the device (`v1/devices/link`) with signed and Kyber prekeys for ACI and PNI
  and an encrypted device name.
- Declared capabilities: `attachmentBackfill`, `replyPrivately`, `sparsePostQuantumRatchet`,
  `usernameChangeSyncMessage`, `optionalPhoneNumber`, `storage` (`WebAPI.preload.ts:2347`).
- History ("link and sync", beta 27/01/2025, [blog](https://signal.org/blog/a-synchronized-start-for-linked-devices/)):
  the phone uploads an encrypted archive. Desktop long-polls `v1/devices/transfer_archive` (up to 1 h; may get
  `RELINK_REQUESTED` or `CONTINUE_WITHOUT_UPLOAD`), downloads it and imports `protos/Backups.proto` frames
  (`ts/services/backups/import.preload.ts`). You get all text, plus media pointers for the last 45 days.
- After linking, Desktop asks the phone for contacts, configuration and the block list (`ts/textsecure/syncRequests.preload.ts`).
- Ongoing sync: ~23 SyncMessage kinds (`protos/SignalService.proto`): sent, read, viewed, deleteForMe, messageRequestResponse,
  blocked, verified, configuration, keys, fetchLatest, call events/log, pniChangeNumber, usernameChange, attachmentBackfill…
- Storage service (`ts/services/storage.preload.ts` + `storageRecordOps.preload.ts`, 7k lines): encrypted manifest + records for contacts,
  groups, account settings, story lists, stickers, call links, chat folders, notification profiles. Two-way merge, retry on conflict.
- The server sends `idle-primary-device` and `critical-idle-primary-device` alerts, shown as banners
  (`ts/util/handleServerAlerts.dom.ts`). Limits ([support](https://support.signal.org/hc/en-us/articles/360007320551)):
  at most 5 linked devices; the phone must come online every 30 days; a linked device idle for 45 days is unlinked.

### Groups v2 (`ts/groups.preload.ts`, ~8k lines)
- Group state lives encrypted on the storage server (`v2/groups`, `v2/groups/logs`); messages carry the master key.
- Daily zkgroup auth credentials come from `v1/certificate/auth/group`; members are encrypted UUIDs. Changes are versioned
  actions, one `build*Change` each (roles, invite links, announcements-only, member labels, ban, terminate).
- Send endorsements are cached per group (`groupSendCombinedEndorsement`, `groupSendMemberEndorsement`).

## 2. Feature set for a credible linked device

Legend: **M** = must-have for v1, **L** = later, **S** = skip for v1.

- Account and sync
  - M: QR linking, device name, detect unlink (401/403), relink flow, idle-primary banners.
  - M: link-and-sync history import (text + recent media), with a "skip history" choice.
  - M: storage service read and write (pins, archive, mute, mark unread, block, nicknames, settings).
  - M: all sync messages above, change-number handling, read-receipt and typing settings from the phone.
  - M: remote config, expiry / "update required" screen, captcha challenge.
  - L: list/unlink other devices, local backups, JSON export (Desktop has both), Secure Backups restore.
  - S: standalone registration (Desktop: nightly/dev only, `ts/types/StandaloneRegistration.std.ts`), Secure Backups subscription.
- Messaging
  - M: 1:1 and group text; sealed sender; sender keys; multi-recipient send.
  - M: delivery and read receipts, typing indicators, each respecting user settings.
  - M: replies/quotes, @mentions, text styles (bold, italic, strike, mono, spoiler).
  - M: reactions; edits (24 h, max 10, unlimited in Note to Self: `ts/util/canEditMessage.dom.ts`);
    delete for everyone (window from remote config) and delete for me (synced).
  - M: disappearing messages (versioned timers, default timer); view-once (open once, then erase, synced).
  - M: images, video, files, long text; voice notes (play, record, speed); paste and drag-and-drop.
  - M: show link previews and stickers. L: generate previews, send stickers. S: sticker creator.
  - M: message requests, block, report spam; safety numbers, key-change notices, verified-state sync.
  - M: Note to Self; new chat by phone number (CDSI) or username.
  - M: native notifications with privacy levels, per-chat mute, mentions-only.
  - M: search over chats and messages.
  - L: polls (show read-only first), pinned messages, member labels, admin delete, sending contacts, GIF search,
    chat folders, notification profiles, chat colours/wallpapers, group creation and admin, invite links,
    set username and username QR, automatic key verification, proxy settings.
  - L: calls (1:1, group, call links, screen share) need RingRTC and a WebRTC fork. Big job.
    v1 should show "incoming call, answer on phone", missed calls and call-log sync.
  - S: stories (hide them; respect "stories off"), payments (MobileCoin), donations and badges.
- Where Lunfa can beat Signal (Telegram UX): app passcode, multiple accounts, scheduled/silent sends,
  search filters, pop-out chats, compact layout, proxy UI. Desktop has none of these.

## 3. What to keep, and what users complain about

### Keep (Desktop does these well)
- ACK only after the session state and plaintext are committed together, in batches (`#decryptAndCacheBatch`).
- Encrypted DB whose key is wrapped by the OS keystore. Pin the backend. Fail loudly, never silently.
  The error dialog offers "copy error" and puts "delete all data" in the hardest-to-click position (`app/main.main.ts:2000-2110`).
- Attachments encrypted at rest. Untrusted MP4/WebP run through libsignal sanitisers.
- Sealed sender and PQ crypto (PQXDH, SPQR) are on by default; all of it is in libsignal.
- Logs scrub phone numbers, UUIDs, group IDs, paths and card numbers (`ts/util/privacy.node.ts`). No analytics.
- Screen-capture protection is on by default on Windows 11, because of Recall (`ts/types/Settings.std.ts:76`).
- Notification privacy setting; the default shows name and message (`ts/types/StorageKeys.std.ts`, `STORAGE_KEY_DEFAULTS`).
- Updates are signed with Signal's own key on top of OS code signing (`ts/updater/signature.node.ts`).
  Builds expire after 90 days, so stale clients don't linger (`scripts/get-expire-time.mjs`).
- Retry receipts plus the send log let broken sessions heal themselves.
- Electron fuses: RunAsNode off, ASAR-only loading; ASAR integrity on macOS/Windows (`scripts/fuse-electron.mjs`).
  Linux builds are reproducible (experimental, `reproducible-builds/README.md`).

### Complaints (GitHub issue numbers, `signalapp/Signal-Desktop`)
- Slow start after time offline. #6604 (open since 13/09/2023): staff blame SQLCipher writes and
  per-message protocol state. Also #1842, #5030, #3010.
- RAM and CPU: #4054 (leak), #7706 (Linux, open 2026), #7983 (8 GB Mac swaps; closed as a feature request),
  #5077 (typing indicator burns CPU/GPU on macOS, open), #5444 (idle CPU).
- Native client wanted: #4775. Signal: "no current plans to drop Electron". Forum threads "Move away from Electron" (94 likes)
  and "Lock the desktop app with a password" (126 likes). Desktop still has no app lock.
- Keyring and DB start-up failures: #6970 (110 comments, open), #7005, #6962 (KDE → Hyprland), #7439, #4513,
  #7944 (keyring backend changes push users onto a plaintext key, open).
- Linux integration: Wayland #5350, #6368, #6740; tray #7992 (8.24 regression, 88 comments), #7995, #4668 (monochrome icon);
  XDG dirs #4975; file dialogs #3961, #6912; ignores system time format #4252; CLI options undocumented #3518;
  `--no-sandbox` #3573; `--user-data-dir` (the only multi-account workaround) broken #7730.
- Packaging requests are the most upvoted: #1630 rpm (291 👍), #1758 AppImage (161 👍), #1639 Flatpak, #7282.
- Product gaps: scheduled/silent messages #4676; search is body-only and capped at 500 (code above).

## 4. Packaging and auto-update

- Linux ([download page](https://signal.org/download/linux/)):
  - Official apt repo, amd64 only, signed (`updates.signal.org/desktop/apt`). Needs glibc ≥ 2.34; the updater warns
    below Ubuntu 22.04 (`package.json` `deb.depends`, `ts/updater/linux.main.ts`).
  - Official AppImage, x86_64: beta from 04/12/2025, production on 22/06/2026 (staff post in the
    [forum thread](https://community.signalusers.org/t/beta-test-the-signal-desktop-linux-appimage/73330)).
    It is GPG-signed and updates itself (`ts/updater/linuxAppImage.main.ts`).
  - ARM64 deb and AppImage: beta since 10/08/2026.
  - Flathub `org.signal.Signal` is unofficial: it repackages the official .deb. It defaults
    `SIGNAL_PASSWORD_STORE=basic`, so the DB key is plaintext (repo README).
  - The snap is community-built by Snapcrafters. openSUSE's RPM was dropped in 04/2026
    (packager comment on #1630: "lack of support from Signal for Linux distribution packaging").
- macOS: universal DMG, per-arch zips for Squirrel updates, hardened and notarised; updates need macOS 13
  (`mac.releaseInfo`). Mac App Store configs exist in `package.json`; I found no confirmed listing.
- Windows: signed NSIS installer for x64 and arm64 (`build:release-win32-all`), differential updates,
  Windows 10 or later. Uninstalling deletes app data (`nsis.deleteAppDataOnUninstall`).
- Updates: Signal's own updater checks `updates.signal.org/desktop` (`ts/updater/`). The .deb is updated by apt; the app spots
  `.signal-postinst` and offers a restart. A server 499 triggers "remote expiry" on top of the 90-day build expiry.

## 5. Third-party clients, trademark, server churn

- Founding position: Moxie on LibreSignal, 05/05/2016: "I'm not OK with LibreSignal using our servers, and I'm not
  OK with LibreSignal using the name 'Signal'" ([#37](https://github.com/LibreSignal/LibreSignal/issues/37#issuecomment-217211165)).
  He called federating again "unlikely". LibreSignal offered to rename, then was abandoned.
- Terms ([signal.org/legal](https://signal.org/legal/)): "You may not use our copyrights, trademarks, domains, logos, trade dress…"
  without written permission; no access "in unauthorized manners". Nothing explicitly bans third-party clients.
- In practice they are tolerated: signal-cli, Molly, Flare, gurk, Whisperfish and presage have run for years.
  Signal says it "cannot guarantee the privacy or security properties of unofficial versions of Signal"
  (TeleMessage affair, 05/2025, [The Register](https://www.theregister.com/2025/05/05/telemessage_investigating/)).
- Signal-Server code plans for third-party clients explicitly:
  - The REST→websocket cutover applies to known user agents only, "at present" (`RestDeprecationFilter.java`).
  - On 23/03/2026 the switch that could block every unrecognised user agent was removed (commit `9dc807a255`).
    On 24/03/2026 an SPQR capability check for third-party clients was added (`46bfc12869`).
    Once enforced, clients without SPQR get 499. Expect enforcement by capability, not by name.
- Server churn breaks unofficial clients. signal-cli's README: "releases older than three months may not work correctly".
  - presage linking broke after Signal Android 8.16/8.17 (409 errors; fixed 07/07/2026,
    [presage#419](https://github.com/whisperfish/presage/issues/419)).
  - libsignal-service-rs: REST endpoints answer 498 "use websockets" ([#365](https://github.com/whisperfish/libsignal-service-rs/issues/365));
    contact sync broke on `aci_binary` (#437); SPQR link parameters (#415).
  - Molly went 3 months without a release (to 11/2026) and missed Signal's security fixes
    ([AlternativeTo](https://alternativeto.net/news/2026/11/signal-fork-molly-goes-3-months-without-updates-leaving-users-exposed-to-vulnerabilities/)).
- Consequences for Lunfa:
  - The LibreSignal case applies to any name built on "Signal", in any language: keep the distinct public name (Lunfa). Don't use Signal's logo or blue bubble. Say "unofficial, not affiliated with Signal".
  - Send our own user agent (`lunfa/<version>`). Never pose as `Signal-Desktop`: that misrepresents the client,
    and the server would apply Desktop's version rules to us.
  - Budget for following libsignal and server changes every few weeks, permanently.
  - The project must be AGPL-3.0 (libsignal is). Qt 6 under LGPL is compatible.

## Top 10 things Lunfa must get right

1. **ACK only after commit.** Commit ratchet state and plaintext in one transaction before ACKing.
   Process idempotently. Park edits, reactions and deletes that arrive before their target.
2. **Key custody.** SQLCipher; random key wrapped by the OS keystore (QtKeychain or `keyring` crate); record the backend.
   Never fall back to plaintext silently; offer a passphrase (doubles as Telegram's passcode). The DB holds the AEP.
3. **Keep up with Signal.** Rust libsignal pinned to a tag; libsignal-net for chat, CDSI, key transparency and proxy.
   Declare only capabilities we really implement (SPQR first). Release often. Ship our own expiry check.
4. **Full linking.** QR provisioning, link-and-sync history import, two-way storage-service sync, unlink/relink handling,
   idle-primary alerts.
5. **Groups v2 done right.** zkgroup credentials, group state and log fetch, sender keys with multi-recipient sealed
   sender and endorsements, readable group-update events.
6. **Complete sync.** Sent transcripts, read/viewed, delete-for-me, message requests, block, verified, config,
   call events. Disappearing and view-once must behave exactly as on the phone.
7. **Fast and lean by design.** Show the UI from the local DB at once; drain the queue in the background. Lazy-load chats,
   virtualised QML lists, typed columns instead of JSON blobs. Set and measure cold-start and RAM targets.
8. **Telegram-grade search.** FTS5 with a CJK/diacritic-aware tokenizer, filters (chat, sender, media, date), no 500-hit cap.
9. **Native desktop integration.** Wayland first; SNI tray with a monochrome icon; xdg-desktop-portal dialogs and Secret portal;
   XDG dirs; system time format; notification privacy levels; screen-capture protection on Windows.
10. **Packaging, name and licence.** Flatpak (Secret portal, never plaintext keys), AppImage, deb/rpm, signed macOS DMG,
    Windows installer. Signed and reproducible updates. A distinct name, AGPL-3.0, an "unofficial" disclaimer.
