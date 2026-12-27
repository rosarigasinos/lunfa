# Creating Signal backups from Lunfa (#45, part 2)

Status: slices 1 and 2 built, 26–27/12/2026 (`crates/lunfa-presage/src/backup/write.rs`,
`write/media.rs`). Import is
on main (#254, #270–#272); this is the other half.

## What the user gets

A folder Lunfa writes that the official apps can restore: Signal's on-device backup
format (`SignalBackups/signal-backup-YYYY-MM-DD-HH-MM-SS/{main,metadata,files}` plus the
shared `files/` media folder), the same format Lunfa already imports. The backup opens
with the account's **recovery key**, the one the phone shows under Settings > Chats >
Backups. Lunfa never asks for it: the phone hands linked devices the account entropy
pool (AEP) at linking, presage keeps it (`fetch_account_entropy_pool`), and the backup
key is derived from it (`BackupKey::derive_from_account_entropy_pool`).

## Format

Same crypto as import, run the other way (`src/archive.rs`, `src/backup.rs`):

| File | What |
|---|---|
| `main` | Backups.proto frames, varint-delimited, gzipped, padded, AES-256-CBC + HMAC-SHA256 with keys from the backup key and our ACI (no forward-secrecy token) |
| `metadata` | `LocalBackup.Metadata`: version 1 and the backup id, AES-256-CTR under the metadata key |
| `files` | `FilesFrame` list of the media names this backup uses (empty in slice 1) |

Frames, in the order the format requires: `BackupInfo`, `AccountData`, the self
recipient and every other recipient (contacts, groups with master key and snapshot),
chats, then chat items in render order, and the "All chats" folder.

**Every backup is checked with libsignal's validator before it is kept**
(`libsignal-message-backup` at the libsignal rev presage pins, `BackupReader`,
reading the encrypted file back). A backup that fails is deleted and the push says
`check_failed` (the validator's reason goes to the log: it can name ids, never text). Nothing half-written is ever left with a final name:
it's written under a temporary name and renamed once it passes.

## What goes in

- Text messages, replies (quotes, cut to libsignal's 2 KiB), reactions, edits (latest
  text only), mentions and deletes ("This message was deleted"), in 1:1 chats, groups
  and Note to Self. Outgoing ticks in 1:1 chats; groups get no per-member ticks yet.
- Contacts with an ACI, with the profile keys and phone numbers presage knows; groups
  with their master key and presage's last snapshot (title, description, members,
  invites, access, timer). A chat with a phone-number-only person, or a group whose key
  isn't known, is left out.
- Left out, as Signal does: disappearing messages that go within 24 hours, view-once
  media.
- Left out, counted as `skipped`: stickers, call lines and group-change lines (they
  need structured frames Lunfa doesn't keep).
- Photos and files (slice 2): each one Lunfa can read is copied, encrypted, into the
  shared `files/` folder (see below) and counted in `files`. One it can't read (gone
  from Signal's servers, or over 128 MiB) keeps its description and Signal's transit
  copy if it had one, so a phone may still download it; it is counted in
  `files_left_out`. Its message stays either way.
- Telegram imports and their local chats: never (only with the opt-in of #86, later).

## Photos and files

Each copy is read the way the timeline reads it: kept in the app database (a backup
import's copy), the folder of an imported backup, or Signal's servers, one download at a
time. It is encrypted as an attachment is, with a 64-byte `localKey`, and named
`hex(sha256(plaintextHash || localKey))` in a folder of its first two characters, as
Signal-Desktop does. The `localKey` is HKDF-SHA256 of the media root key and the file's
hash, so the same file has the same name in every backup of the account: a later backup
reuses the copy (when its size is right and its MAC checks) and writes only new files.
Each copy is written to a hidden file, synced and renamed; hidden files a crash left are
swept after 6 hours. A backup that fails keeps the copies it wrote; the
next one reuses them. Nothing removes copies no backup uses any more: that comes with
rotation (slice 3).

## Account settings

`AccountData` is what the phone takes as its settings on a restore. Lunfa writes what it
knows from the phone's sync (read receipts, typing indicators, link previews, sealed
sender indicators, stories, story view receipts) and Signal's defaults for the rest:
phone number shared with nobody, standard media quality, Android's auto-download
defaults, system theme. Profile name, username, PIN and subscriptions are not written.

## What can be lost on a restore

A restore on a phone **replaces** its history and settings with the backup's. Lunfa knows
less than the phone: some account settings, chat colours, wallpapers, sticker packs,
notification profiles, and media older than Link & Sync's 45 days. The UI must say so
before the first backup, and a restore of a Lunfa backup is a last resort, not a sync.

## The media root key

`BackupInfo.mediaRootBackupKey` must be the account's real one: a restore makes it the
phone's, and a made-up one would break the media of a paid Secure Backup. presage drops
it at linking, but the phone also sends it in the `Keys` sync message, which Lunfa reads
in its receive loop and keeps in the app database (`backup_keys`, schema 22). No fork
patch. When it isn't known yet, `create_backup` sends a Keys sync request and waits up
to 2 minutes (`waiting_for_phone`); with no answer it ends `no_media_key` and writes
nothing.

## Slices

1. **Built.** `create_backup {account, folder}` answers `backup_create_started`, then
   pushes `backup_create {state}`: `waiting_for_phone`, `writing {done_messages,
   total_messages}`, `checking`, then `done {snapshot, folder, chats, messages, skipped,
   files, files_left_out}` or `failed {reason: no_media_key | not_read | not_written |
   check_failed}`; `lunfa-cli backup --to FOLDER`. Text only, validated, written to a
   folder the user picks; the folder name uses local time, as Signal's do. The frames are
   built in memory, compressed (a 100k-message history is a few tens of MB); streaming
   to disk can come with media. No cancel yet. No UI yet.
2. **Built.** Photos and files into `files/`, deduplicated by name; `done` gains
   `files`. Progress is pushed after each message with files, since downloads are slow.
   No free-space check yet.
3. Schedule and rotation (keep the last N; Signal keeps 2), from the UI's settings.
