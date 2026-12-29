# Lunfa's forks of presage and libsignal-service-rs

Lunfa pins presage by git rev (`SPEC.md`, D2). Since 25/12/2026 it pins it from its own
forks, because two features (upload progress, group sends) need small patches that
upstream doesn't have yet.

**Fork patches must not change presage's store schema** (coordinator, 25/12/2026): a
migration ties a user's database to the fork, and an older Lunfa build or upstream presage
would refuse to open it. Keep anything new in Lunfa's app database instead.

| Fork | Upstream | Base rev (upstream) | Lunfa pins | Patches |
|---|---|---|---|---|
| [rosarigasinos/presage](https://github.com/rosarigasinos/presage) | whisperfish/presage | `529da9b` | `1eb7b99` | 7 |
| [rosarigasinos/libsignal-service-rs](https://github.com/rosarigasinos/libsignal-service-rs) | whisperfish/libsignal-service-rs | `bd40cb4` | `af28066` | 6 |

Both pinned commits are on the forks' `lunfa/2026-12-25` branch (Nico, 25/12/2026). Never
rewrite a `lunfa/` branch: a bump gets a new one.

The base revs are the ones upstream presage pins: libsignal-service-rs's base is the rev
in presage's `presage/Cargo.toml`. Lunfa's root `Cargo.toml` points `presage` and
`presage-store-sqlite` at the presage fork, and swaps libsignal-service-rs for its fork
with `[patch."https://github.com/whisperfish/libsignal-service-rs"]`. presage's own
`Cargo.toml` is left untouched, so the presage patch stays small. `deny.toml` allows
exactly these two fork URLs.

Nico chose forks over vendoring on 25/12/2026, knowing it means carrying the patches at
every upstream bump. The forks now carry more patches (7 + 6) than SPEC.md D2's vendoring
trigger (about three per fork), and Nico chose to stay with forks anyway: don't vendor
without asking him.

## The patches

| # | Fork | Commit | What it does | Lunfa uses it in | Drop it when |
|---|---|---|---|---|---|
| 1 | libsignal-service-rs | `516ff48` "Report attachment upload progress" | `MessageSender::upload_attachment_with_progress` and `push_service::UploadProgress`: an optional callback hears the encrypted bytes handed to the HTTP client so far, and the upload's total. CDN2/CDN3 bodies stream in 64 KiB pieces only when a callback is given. `upload_attachment` is unchanged. Has a unit test (`push_service::cdn::tests`). | `lunfa-presage/src/send_files.rs` | upstream has an upload progress hook |
| 2 | presage | `d63cb73` "Add Manager::upload_attachment_with_progress" | Passes the callback through `Manager`. Needs patch 1. | `lunfa-presage/src/send_files.rs` | upstream presage exposes it, or exposes `new_message_sender` |
| 3 | libsignal-service-rs | `eb0933e` "Let a group send leave out the sent transcript" | `MessageSender::send_message_to_group_with_sync(…, sync: bool)`; `send_message_to_group` passes `true` as before. | group retries, `lunfa-presage/src/send.rs` | upstream lets a group send skip the transcript |
| 4 | presage | `e0e7e5d` + `d30db42` "Keep announcements_only and report each member's group send", "Leave the store schema alone" (a bump can squash them into one) | `Manager::send_message_to_group_members` → `GroupSendReport` (each member's result; with `only`, a retry to those members, no transcript, no second save), `Manager::fetch_group` (fresh from the group server, saves nothing). Needs patch 3. Net change: `presage/src/manager/` only. | group delivery and admins-only groups (#255), `lunfa-presage/src/send.rs`, `groups.rs` | upstream has per-member group results and a group fetch |
| 5 | libsignal-service-rs | `289f572` "Fetch a group's membership token for the calling server" | `GroupsManager::group_call_token`: `GET /v1/groups/token` for the group's `ExternalGroupCredential` (the proto was already there). Additive. | whether a group call still runs (#32), `lunfa-presage/src/calls.rs` | upstream exposes the external credential |
| 6 | presage | `cbc3a1e` "Add Manager::group_call_token" | Passes it through `Manager`. Needs patch 5. | as patch 5 | upstream presage exposes it |
| 7 | presage | `b54ab73` "Add Manager::set_group_disappearing_timer" | Builds the timer change (libsignal-service's `build_modify_disappearing_messages_timer_action`), has the group server sign it (`modify_group`), saves the group's new state and sends the change to the members; `send_message_to_group_members` keeps a `group_change` the caller set. No store schema change. Nico OK'd it 27/12. | a group's timer (#38), `lunfa-presage/src/timers.rs` | upstream presage can change a group's timer |
| 8 | presage | `0f824aa` "Add OnNewIdentity::TrustReceivingOnly" | A changed identity key is trusted when receiving; when sending, `presage-store-sqlite` saves the new key and answers "not trusted", so libsignal refuses the send before anything is encrypted (`UntrustedIdentity`). The next send trusts the saved key. Has a unit test (`protocol::test::changed_identity_is_refused_once_when_sending`). No store schema change. Nico OK'd it 27/12. | safety numbers: a key that changes during a send stops it (`lunfa-presage/src/identity.rs`, `accounts.rs`, `send.rs`) | upstream presage can refuse a changed key only for sending |
| 9 | libsignal-service-rs | `67dc429` "Hold one lock per account around every session operation" | `SessionStoreExt::session_lock` (default `None`) and `new_session_lock`. `ServiceCipher` holds the lock around the decrypt in `open_envelope`, sender key distribution messages and `encrypt`; `MessageSender` around `process_prekey_bundle` and session deletes. Never around the network. Without it, a decrypt (a delivery receipt) beside an encrypt on one session stores the old sending counter back and the next message can't be read (live run 28/12; Lunfa test `a_message_read_while_one_is_sent_loses_the_next_unless_both_hold_one_lock`). Nico OK'd it 28/12. | every send and receive | upstream serializes session operations |
| 10 | presage | `33f4521` "Share one session lock per account's store" | `SqliteStore` keeps one lock, shared by clones and the ACI and PNI stores (test `one_account_s_sessions_share_one_lock`); `clear_sessions` and `send_session_reset`'s archive step hold it. Needs patch 9. No store schema change. | as patch 9 | as patch 9 |
| 11 | libsignal-service-rs | `82f82cb` "Let a test send Staging to its own mock server (test-servers feature)" | Feature `test-servers`, off by default: `ServiceConfiguration::test_servers(url, ca, trust_root, zk_params)` and `configuration::use_test_servers`, which sends every `SignalServers::Staging` connection in the process to that server. Production is never redirected; TLS is verified against the given CA only. 55 lines, nothing changes without the feature. Nico OK'd it 28/12. | lunfa-presage's tests only (a dev-dependency; `cargo xtask layers` fails if a shipped build turns it on): `tests/mock_server.rs`, docs/mock-server.md | upstream has a way to point at a test server |
| 12 | libsignal-service-rs | `af28066` "Let a client acknowledge an envelope once it has handled it" | `MessagePipe::stream_acked_later` yields each envelope with its `Ack`, sent when the client says; `stream` acks on read as before. Nico OK'd it 29/12. | presage's receive loop (patch 13) | upstream acks after handling |
| 13 | presage | `3795380` `ef28189` `6245e74` `f9b9da2` `1eb7b99` "Save a received message before its envelope is acknowledged" and its follow-ups | A message is acked only once it's saved: decryption's key writes wait (`deferred.rs`) and go in one SQLite transaction with the message (`ProtocolWrites::write_all`); a store failure (`Error::Store`, `IoError`) leaves it unacked, yields `Received::StoreFailed` and takes the queue again in order on a new connection, waiting 1 s doubling to 60 s; other save errors are acked and shown. Needs patch 12. No store schema change. Nico OK'd it 29/12. | `crates/lunfa-presage/src/receive.rs` (`StoreFailed`); mock tests `a_text_acknowledged_as_lunfa_is_killed_is_kept`, `a_text_whose_save_fails_comes_again` | upstream acks after saving |

Lunfa's side of patches 1 and 2 is upload progress for sent files (#35): `Event::UploadProgress`.
The research is in `research/upload-progress.md`.

## Bumping presage

Do this whenever Lunfa wants a newer upstream presage.

1. Pick the new upstream presage rev `P`. Read the libsignal-service-rs rev `L` that
   `presage/Cargo.toml` pins at `P`.
2. libsignal-service-rs fork, in a checkout with both remotes:
   ```sh
   git fetch upstream            # https://github.com/whisperfish/libsignal-service-rs
   git checkout -b lunfa/<date> L
   git cherry-pick 516ff48 eb0933e 289f572 67dc429 82f82cb af28066   # every patch in the table, in order
   cargo test --lib push_service::cdn
   git push origin lunfa/<date>
   ```
   Then check the session lock: `cargo test --lib` and, in Lunfa after step 4,
   `cargo nextest run -p lunfa-presage a_message_read_while_one_is_sent`.
   On a conflict, redo the patch by hand: they only touch `src/push_service/cdn.rs`,
   `src/sender.rs`, `src/cipher.rs` and `src/session_store.rs`. If upstream changed the upload path a lot, check that the callback is
   still called from the body that goes on the network, not from the copy into memory.
3. presage fork, the same way: branch from `P`, cherry-pick `d63cb73 e0e7e5d d30db42 cbc3a1e b54ab73 0f824aa 33f4521 3795380 ef28189 6245e74 f9b9da2 1eb7b99`, then check it
   builds against the patched libsignal-service-rs. Add to presage's root `Cargo.toml`,
   for the check only (don't commit it):
   ```toml
   [patch."https://github.com/whisperfish/libsignal-service-rs"]
   libsignal-service = { path = "../libsignal-service-rs" }
   ```
   and run `cargo check -p presage` and `cargo test -p presage-store-sqlite`
   (`one_account_s_sessions_share_one_lock`). Push the branch.
4. Lunfa: set the two `rev`s in the root `Cargo.toml` (presage and the libsignal-service
   `[patch]`) to the new fork commits, run `cargo update -p presage -p libsignal-service`,
   check that `Cargo.lock` only moved those, then run `cargo ci`. Update the table above.
5. If a patch landed upstream, drop it from the fork instead of cherry-picking it, and
   remove its row. When no patch is left, point Lunfa back at upstream (root
   `Cargo.toml`, `deny.toml`) and delete this file's table.

Never push a rewritten history over a branch an old Lunfa commit pins: each bump gets a
new branch, so every rev `Cargo.lock` ever named stays reachable.

## Rules

- Keep each patch small and generic, so it could go upstream as it is. Nothing is offered
  upstream for now (CLAUDE.md: no outreach yet).
- One commit per patch, with the why in its message. A new patch adds a row above.
- SPEC.md D2's vendoring triggers still apply: more than about three patches, or a bump
  that keeps breaking them, means vendoring into `vendor/` is worth asking Nico about.
