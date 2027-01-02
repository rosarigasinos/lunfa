# Testing against Signal's mock server

Lunfa's end-to-end tests run the real core and the presage backend against
`@signalapp/mock-server`, the server Signal Desktop's own integration tests use
(Signal-Desktop `ts/test-mock/`). It is AGPL-3.0-only, like Lunfa, and published on npm.
It plays Signal's chat server (HTTP, websockets and gRPC) and the phones: a mock
primary device links Lunfa, encrypts and decrypts with libsignal, and sends receipts.

Run it with `cargo xtask mock` (needs Node 22 or newer). CI runs it in the `checks` job
on every PR, after the other tests, in about 15 s.

## How it fits together

| Piece | Where | What |
|---|---|---|
| Harness | `crates/lunfa-presage/tests/mock-server/harness.js` | Starts the mock server on 127.0.0.1, takes JSON-line commands (`phone`, `link`, `send_text`, `auto_receipts`, `faults`, `received`) |
| Tests | `crates/lunfa-presage/tests/mock_server.rs` | Lunfa runs as a child process (the test binary re-runs itself as `lunfa_child`): `Core::spawn_with_startup` on `PresageBackend`, logging set up as `lunfa-cli` does it, a keyring in files so it survives a kill, driven by JSON commands as `lunfa-cli session` takes them |
| Switch | libsignal-service-rs fork, feature `test-servers` (docs/forks.md, patch 11) | `use_test_servers(Some(cfg))` sends `SignalServers::Staging` to the mock server. A dev-dependency of lunfa-presage only |
| Guards | `cargo xtask layers`; the fork itself | `layers` fails if any build without dev-dependencies turns on `test-servers`, or if anything outside a `tests/` folder calls `use_test_servers`; the feature refuses to compile without debug assertions, so no release build can have it |

TLS stays on: the client trusts the mock server's own CA and nothing else. Production is
never redirected, even in a test build.

The harness fills three gaps between the mock server and libsignal-service-rs, each
copied from the mock server's own handler and marked in the code:

- websockets come as HTTP/1.1 upgrades (the mock server only takes HTTP/2 CONNECT);
- `PUT /v1/devices/link` comes over HTTP, logged in by phone number;
- gRPC `Keys/GetPreKeys` (logged in), which the mock server leaves out.

Each test keeps its data folder (`Pair::data`) to its end: one left to drop goes while
Lunfa runs, and Lunfa then reads chats from presage's store instead of its own database
(the first three tests did, until 28/12).

To check that a test fails without a fork patch, build against a local copy of the fork
with the patch taken out, and give the patch file to nextest itself:
`cargo nextest run --config local-forks.toml ...`. Given to cargo instead
(`cargo --config local-forks.toml nextest run`), it reaches `cargo tree` but not nextest's
own build, so the test runs on the pinned fork and seems to pass without the patch.

It also redelivers an envelope whose connection closed before Lunfa acknowledged it, as
Signal's server does.

## The tests

| Test | Catches |
|---|---|
| `every_text_sent_while_receipts_come_back_arrives_exactly_once` | The 28/12 lost messages: a delivery receipt decrypted beside an encrypt stored the old counter. 40 texts, receipts at once, 0 to 30 ms delays. Without the session lock (forks patches 9 and 10), some are unreadable on every run (5 of 5 on its first base, 4 of 4 on main with #328's send lock in, 28/12); with it, 0. Timing-based: the deterministic proof is the unit test `a_message_read_while_one_is_sent_loses_the_next_unless_both_hold_one_lock` |
| `every_text_received_over_a_dropping_connection_is_kept_exactly_once` | Receiving while the connection drops every 4th envelope, some before the ack: each text shown once and kept once |
| `a_kill_while_sending_loses_no_text_and_retry_sends_each_once` | SIGKILL after the first of 10 texts goes out, restart on the same folder: every text still in history, none left `sending`, the ones that didn't go out are `failed`, and Retry gets each to the phone exactly once. It found a bug (fixed here): at the restart a receipt kept by presage at the same millisecond as an unsent text marked it `sent`, so it was lost with no Retry (about 1 run in 5) |
| `a_text_said_sent_before_a_kill_is_never_shown_failed` | Five texts, Bob's receipts at each message's own millisecond (presage's store then keeps the receipt in the text's place), SIGKILL right after the last "sent": after the restart none shows "Not sent". A guard for `outbox::went_out`, which marks a text sent as its send returns |
| `a_text_acknowledged_as_lunfa_is_killed_is_kept` | SIGKILL the moment Lunfa acknowledges one of Bob's texts (`kill_on_ack`), six times: after each restart every text is in history exactly once, with no "couldn't be read" notice. Without forks patch 12 the first is lost every run: libsignal-service acked each envelope as it read it, before it was decrypted and saved |
| `a_text_whose_save_fails_comes_again` | presage's store held busy past its 30 s wait while one of Bob's texts arrives, so its save fails: it isn't shown, acknowledged or kept, and none of its key updates are written; after a restart the server's second copy decrypts and is kept exactly once, in presage's store too. Fails on patch 12's first version, which acked a failed save |
| `a_dead_connection_freezes_nothing_and_loses_nothing` | The network goes dead without a word (`faults {stall}`: websockets silent both ways and never closed, new connections and requests held): Lunfa still answers within 1 s and shows the text waiting; after `reconnect` (what the app sends on a network change) Bob's texts from meanwhile arrive within 20 s, before a keepalive (30 to 60 s) could notice, each once; the hung text reaches Bob once and shows sent. Fails without the `reconnect` |
| `a_text_deleted_for_us_offline_stays_gone_after_a_restart` | One of Bob's texts deleted for us while the network is dead, then SIGKILL: after the restart it's still gone. presage drops its copy only once the sync to our other devices goes out, so before #348 the startup copy into the app database brought it back |
| `a_reconnect_asked_too_soon_comes_once_the_connection_is_ten_seconds_old` | The network dies within 2 s of a connect and comes back; the app asks to reconnect 5 times while the connection is younger than 10 s (`wake::KEEP_FRESH`). The asks are held, not dropped: Bob's text arrives within 20 s (dropped, it took 57 s, waiting for the keepalive), once, and the 5 asks make one reconnect. Fails without the hold |
| `two_messages_in_one_millisecond_are_both_kept` | Our text and Bob's at the same millisecond in one chat: both kept and shown. presage's store keeps one per chat and millisecond, so this holds only for Lunfa's own database (from the first copy after linking on) |
| `a_new_safety_number_holds_our_text_until_accepted` | Bob reinstalls (`reinstall`: new identity key, registration id and keys, no sessions). Our next text is refused with `untrusted_identity` and nothing reaches his phone; `list_held_people` names him; after `accept_safety_number` and Retry it arrives exactly once; his texts with the new key are read. Fails without the reinstall |
| Every test, at the end | `no_one_is_named_in`: the log (stderr and `get_log`, also of the killed process) has no phone number, ACI, PNI or profile name of either side, with or without dashes and `+` |

## The staging runs of 27 and 28/12, and what would catch each

| Found live | Fixed in | Test today | Can the mock server catch it? |
|---|---|---|---|
| Lost messages: two sends at once on one session | #328 | crypto-level unit test | Partly: the first test sends concurrently; not checked without #328's lock |
| Lost messages: a receipt decrypted while sending | forks patches 9, 10 | crypto-level unit test, on the fork's own lock and cipher | **Yes: the first test** (4 of 4 runs fail without the lock) |
| A kill mid-send lost the sender's own copy | #331, #333, #334 | unit tests | **Yes: the kill test** (and it found the false `sent` above) |
| A linking code ran out after 90 s, no new one | #298 | unit tests | Yes: the harness can close the provisioning socket before the scan |
| No history transfer offered at link | not a bug (the tester's QR had a trailing newline) | none | Partly: check the capability Lunfa's link URL asks for |
| Keyring key shared across data folders (data loss) | #306 | `xtask keyring-matrix` | No: keyring, not the server |
| A dead connection after suspend or a Wi-Fi switch | #299, #319 | unit tests | **Yes: the dead-connection test** |
| Freezes while a send waits on a bad network | #323, #326 | core tests on a fake backend | **Yes: the dead-connection test** (commands answer within 1 s) |
| Safety number changes during a send | #311, #313, #316 | presage-level unit tests | **Yes: the safety number test** |
| App database stall under load | #318 | unit test | Yes, nightly: a burst of incoming messages while loading pages |
| Numbers or ids in logs | #305 | redaction unit tests | **Yes: every test scans its log** |
| Memory growth over hours | none needed | none | Partly: the nightly soak prints memory at the start and end; no limit yet |
| A text received just before a crash or kill | forks patch 12 | none | **Yes:** `a_text_acknowledged_as_lunfa_is_killed_is_kept`, and the soak's kill rounds (found by the soak, 29/12) |
| Sending bubbles vanish after switching chats | #333 | none | UI: needs the Qt app under Xvfb against the mock server |

## Plan

- **Every PR (Linux `checks` job):** `cargo xtask mock`: the seven tests above, each with the log
  scan. Keep the whole run under a minute (about 20 s today).
- **Nightly (`.github/workflows/nightly.yml`, 03:00 UTC, about 30 runner minutes):**
  `cargo xtask soak`, 20 minutes of `soak_both_ways_through_bad_networks_and_kills`:
  each round Bob writes 5 and Alice 10, with the network slow, dropping or plain in turn;
  every 7th round the network is dead for 3 s,
  every 5th Lunfa is killed mid-send and restarted, and failed texts are retried. In the end every text is in Bob's phone and
  Alice's history exactly once, nothing unreadable, nothing left sending or failed, no
  name in any log; it prints Lunfa's memory at the start and end. Locally:
  `LUNFA_SOAK_MINUTES=2 cargo xtask soak` (default 1). Kill rounds receive too
  (`KILL_WHILE_RECEIVING`) since forks patch 12; before it, a kill there lost a text
  (found by this soak, 29/12). A kill after a text is saved but before its key
  updates are written can notify twice: the copy that comes again decrypts and is
  saved again, but in the same place (a message's id is its time and author), so it
  shows once. Accepted (29/12): the window is a few milliseconds and nothing is lost.
  Next: the Qt app under Xvfb against the mock server for the
  timeline cases.
- **Order matters.** The harness hands each Lunfa its envelopes in order, one at a time,
  as Signal's server does. Don't deliver them in parallel or add a random delay that can
  reorder them: after a reconnect the backlog then comes shuffled, and libsignal's
  post-quantum ratchet (SPQR) refuses a message from too far back ("post-quantum ratchet
  error: Key already requested", logged as "invalid Whisper message: decryption
  failed"). Every later text from that sender is then lost. The soak found this on
  29/12: 34 of 140 lost with shuffled delivery, none in order. Both sides' sessions
  were consistent, so it came from the harness, not from Lunfa.
- **Manual on staging:** what the mock server can't be: linking with a real phone (QR,
  history transfer offer), Signal's real rate limits and server quirks, notifications
  and tray on Nico's desktop, and every release candidate before Nico's daily use.
