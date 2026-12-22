# Rust + Qt/QML stack for Lunfa

Research date: 05/12/2026. Repos read (shallow clones in `~/code`): presage, libsignal-service-rs,
flare, flare-backend, gurk-rs, whisperfish, cxx-qt, qtbridge-rust. One example from each Qt binding
was built and run here (Arch, Qt 6.12.1).

## TL;DR

- The Rust Signal stack works and is maintained, but it is git-only and AGPL-3.0. Signal server changes break it 4–6 times a year. Plan for same-week hotfix releases on every OS.
- Build on presage + presage-store-sqlite, through flare-backend (Flare's new UI-agnostic layer). Add your own relational message store: presage keeps each message as an opaque protobuf blob.
- No Rust stack has history transfer on link or storage-service write-back; calls exist only as an experiment in Whisperfish. A freshly linked client starts with empty chats.
- Use CXX-Qt for v1. Qt Bridges is nicer to write, but it is a 0.4 tech preview. Its macOS support is "experimental", it compiles against Qt private headers, and it has no image providers. Keep the binding in one thin crate so you can switch when Qt Bridges leaves preview (planned Q1 2027).
- Ship through Flathub (KDE 6.11 runtime), a notarized DMG, and MSIX via the Microsoft Store (free, Store-signed). Use SQLCipher with a random key in the OS keyring, a passphrase fallback, and a timeout on every keyring call.

## 1. Signal backend in Rust

### Three layers
- **libsignal** (signalapp, AGPL-3.0-only). The official Rust core: protocol, zkgroup, usernames, message-backup, device-transfer, net. Its README says "Use outside of Signal is unsupported" and APIs are "subject to change without notice". 85 releases in 12 months (v0.86.7 → v0.109.1). Git tags only.
- **libsignal-service-rs** (Whisperfish team, AGPL-3.0). A port of libsignal-service-java: websocket, provisioning, send/receive, attachments, groups v2 operations, storage service, optional CDSI. 157 commits in 12 months. It pins libsignal v0.108.2, one week behind. MSRV follows libsignal (Rust 1.93.1). Needs Signal's curve25519-dalek fork via `[patch.crates-io]`.
- **presage** (whisperfish org, AGPL-3.0-only; gferon plus the Flare and gurk developers). A high-level `Manager` and a `Store` trait; `presage-store-sqlite` uses sqlx + SQLCipher. 102 commits in 12 months. The last tag is 0.7.0 (14/05/2025); every client pins a git rev. crates.io only has a stale presage 0.3.0 (2023); libsignal-service-rs and presage-store-sqlite are not published.

### What presage supports (HEAD 529da9b, 28/11/2026)

| Feature | State |
|---|---|
| Link as secondary device (QR) | Yes (`link_secondary_device`). Broke upstream for several days in 03/2026 |
| Register as primary (SMS/voice) | Yes, but fragile: Flare switched it off for a while in 03/2026 |
| 1:1 and groups v2 messaging | Yes |
| Group admin (create, members, invite links) | Primitives exist in libsignal-service-rs `groups_v2`; presage does not expose them |
| Attachments, voice notes, link previews | Yes: download, decrypt, sha256 check, upload |
| Reactions, edits, deletes, receipts, typing | Yes, as protobuf content. The UI must interpret it (no reaction helpers) |
| Stickers, stories, username lookup | Yes |
| Polls, pinned messages | Protobuf fields only, no helpers |
| Storage service | Read only: contacts, groups, settings, blocked. No write-back |
| Contact discovery by phone (CDSI) | Optional `cdsi` feature; pulls in BoringSSL |
| History transfer on link ("Link & Sync") | No. presage issue #396 is open; the ephemeral backup key is stored but unused |
| Calls | No. Only call events and TURN credentials; audio/video needs RingRTC |
| Message storage | One raw protobuf blob per message (`thread_messages.content_body`): no text search, no relational reactions |

### How often Signal breaks it
- Flare hotfixes for Signal-side changes in 2026: 01/03 (app would not start), 02/03 (receive loop kept restarting), 09/03 (linking "broken since a few days ago"), 15/10 (sending failed on websocket errors), 05/11 (attachment upload failed).
- Forced relinks: Flare 0.17.1 (10/2025). gurk has needed several.
- presage usually has a fix within 1–7 days. A Lunfa build a few weeks old may stop working.
- So: a daily canary build against presage `main`, and a release path that ships a dependency bump to all three OSes the same day.

### Licence and policy
- Everything above is AGPL-3.0, so Lunfa must be AGPL-3.0. That is compatible with Qt (LGPL-3/GPL-3), CXX-Qt (MIT/Apache) and Qt Bridges (LGPL-3).
- Publish the source of every binary. The Microsoft Store takes GPL apps (GIMP is there).
- Signal does not support third-party clients. Flare, gurk, Whisperfish and signal-cli are tolerated, not endorsed.

## 2. Prior art

### Flare (GTK4/libadwaita, Flathub `de.schmidhuberj.Flare`)
- Now runs on **flare-backend** (gitlab.com/schmiddi-on-mobile/flare-backend, AGPL, started 05/2026):
  - `ftypes`: clean message types with no protobuf digging. One error type that carries severity and a "how to fix" hint.
  - `fmanager`: a `Manager` loop calls your `SignalClient` trait (setup choice, QR code, `queue_empty`, `on_message`). A cloneable `ManagerHandle` sends messages and fetches attachments.
  - `fstore`: wraps the presage store; a relational store is planned. `flare-repl` is a CLI example.
- It blocks sending before `queue_empty` and documents presage's other gotchas (hold notifications until then: the message may already be read on the phone).
- It is UI-agnostic, which makes it the most reusable piece for lunfa. Risk: one maintainer wrote 99 of the last 100 commits.
- The hang: `src/backend/manager.rs` calls oo7 `Keyring::new()`, `unlock()`, `search_items()` and `create_item()` with no timeout. A Secret Service that never answers blocks setup forever.
- Flathub build: a release tarball with vendored crates (no network), a protobuf module for `protoc`, GNOME 50 runtime + rust-stable. The app is a 15 MB download.

### gurk-rs (terminal client, v0.11.0, 26/11/2026)
- presage plus its own sqlx store. SQLCipher is built with a **Rust crypto provider** (boxdot rusqlite fork), so there is no OpenSSL.
- Passphrase sources, in order: CLI flag, config, an external command (`GURK_PASSPHRASE_COMMAND`, e.g. `pass`), macOS Keychain, prompt. A good fallback chain.
- Ships prebuilt binaries (GitHub Releases, cargo-binstall).

### Whisperfish (Sailfish OS, Qt 5 + QML + Rust)
- The only mature QML + Rust Signal client. It uses libsignal-service-rs directly, not presage.
- Binding: qmetaobject-rs (no crates.io release since 11/2023), `qmeta-async` to run futures on the Qt loop, and actix actors. Do not copy the binding.
- Patterns worth copying:
  - An own relational store (diesel + SQLCipher), separate from protocol state.
  - "Observing models": the store emits table-change events and each QML model re-queries what it watches (`whisperfish-store/src/store/observer`, `whisperfish-model-macro`).
  - QML image providers for blurhash placeholders.
  - Recipient merging (ACI/PNI/phone number) is hard. Read `recipient_merge.rs` before designing contacts.
- Calls exist only as an experimental `calling` feature on a RingRTC fork. Its README still leaves calls, message editing and an encrypted attachment store unchecked.

### Rust + QML apps on Flathub to copy packaging from
- KDE's Rust tutorial app (CXX-Qt + Kirigami): a full Flatpak recipe (KDE runtime, rust-stable, Corrosion, `flatpak-cargo-generator`).
- Lightkeeper (`io.github.kalaksi.Lightkeeper`): Rust + QML (qmetaobject-rs) on `org.kde.Platform` 6.11, `cargo-sources.json`, qtkeychain.
- DeltaTouch: Delta Chat's Rust core with a QML UI on the KDE 5.15 runtime.

## 3. Qt Bridges vs CXX-Qt

| | Qt Bridge for Rust | CXX-Qt (KDAB) |
|---|---|---|
| Version, status | 0.4.1 (29/10/2026). Tech preview since 27/10/2026; out of preview planned Q1 2027 | 0.10.0 (24/08/2026). Since 2021; "in production use for years" |
| API churn | Breaking changes in 0.2, 0.3 and 0.4 | Still 0.x; 0.7 → 0.10 took 22 months |
| Licence | LGPL-3.0-only or commercial | MIT or Apache-2.0 |
| Qt | 6.10+ (6.12 recommended). Compiles against Qt private headers (`qobject_p.h`, `qqmldata_p.h`) | Qt 5.15 and all of Qt 6. Public API only |
| Platforms | Linux x86_64, Windows x64, macOS arm64 "experimental" | CI on Linux, Windows, macOS, WebAssembly |
| Writing a QObject | `#[qobject]` on a plain struct or impl; `#[qslot]`, `#[qsignal]`, `qproperty!` | A `#[cxx_qt::bridge]` module with `extern "RustQt"`, `Pin<&mut Self>`, Qt types (`QString`) in Rust |
| List models | `QListModel` trait shaped like a Vec; view updates are automatic; `#[derive(QModelItem)]` for roles | Subclass `QAbstractListModel`; call `begin_insert_rows` yourself; can override `fetchMore` |
| Threads, tokio | `QThreadHandle::invoke_mut(closure)` from any thread | `qt_thread().queue(closure)` via `cxx_qt::Threading` |
| Custom items, image providers | Not yet: bases are only QObject, list/table/item models, QParserStatus | Yes: subclass `QQuickPaintedItem` in Rust; small C++ files for image providers |
| QML tooling | qmlls/qmllint cannot see Rust types; Qt expects to fix this by 1.0 | `QmlModule` in `build.rs` emits qmltypes and compiles QML ahead of time |
| Runtime safety | Objects are `Rc<RefCell<T>>`; a conflicting borrow (e.g. an interrupted QML → Rust call chain) panics at runtime | Normal Rust borrows on `Pin<&mut Self>` |
| Build | One crate, no `build.rs`; `qmake` in PATH and a C++ compiler | `cxx-qt-build` in `build.rs`, or CMake + Corrosion. Cargo-only Linux builds need lld, mold or gold, not GNU ld.bfd |
| Test here | `host_monitor` (tokio + reqwest): release build 1 min 40 s, 152 crates, runs | `qml-minimal-no-cmake`: release build 1 min 05 s, 102 crates, runs (gold linker) |

- They coexist. Qt Bridge uses cxx-qt-lib 0.10 inside, and both can register types in one QML engine. Rust-side interop is planned.
- Both keep QObjects on the Qt thread and take closures from tokio threads, so the app architecture is the same either way.
- Cristián's point holds for both: all drawing lives in QML. A custom visual is a QML component in your QML module, or rarely a `QQuickItem` subclass registered as a QML type. There is no `QWidget` + `paintEvent`.

### Recommendation for v1: CXX-Qt
1. Maturity: years in production, a permissive licence, and KDE's official Rust path (docs, Kirigami, Flatpak tutorial).
2. Platforms: CI-tested on all three OSes. Qt Bridges marks macOS experimental and does not list Linux aarch64, which Flathub also builds.
3. Flatpak robustness: private headers tie a Qt Bridges binary to one Qt build, so a KDE runtime update could break it. CXX-Qt uses only public API.
4. What a chat app needs: an image provider that decrypts attachments in memory, custom items (voice-note waveform, QR code), and `fetchMore` for history. CXX-Qt does all of these today.
5. Tooling: QML autocompletion and linting know your Rust types, and ahead-of-time QML compilation starts faster.
- Cost: more boilerplate and C++ vocabulary. A thin bridge crate (below) contains it.
- Revisit at Qt Bridges 1.0. If it adds image providers, C++ interop and tooling, move the facades over one by one.

### Keep it swappable
```
crates/lunfa-core  pure Rust, no Qt: flare-backend/presage, app DB, keyring, startup state machine
crates/lunfa-cli   headless client on the core (link, send, receive, --diagnose)
crates/lunfa-qt    the only crate that knows the binding: 5-6 facade QObjects and models
qml/                 the UI; talks only to the facades
```
- Core API: a `Command` enum in (mpsc), an `Event` enum out (broadcast), and read queries that return plain structs.
- Facades: `App` (startup phase, errors), `ChatList`, `Timeline` (one per open chat), `Composer`, `Media` (image provider), `Settings`.
- Rules: no Qt types outside `lunfa-qt`, and no logic inside it. camelCase names in QML (`#[cxx_name]` or `ConvertToCamelCase`). One QML contract file lists names, roles and signals.
- Switching binding then means rewriting `lunfa-qt` only. QML and the core stay as they are.

## 4. Packaging and CI

### Linux: Flatpak first
- Runtime `org.kde.Platform//6.11` plus `org.freedesktop.Sdk.Extension.rust-stable`. KDE 6.12 is not on Flathub yet; move when it lands.
- The first install pulls the KDE runtime unless it is already there: about 400 MB to download, 1 GB on disk. The GNOME runtime Flare needs is the same size. The app itself should be 15–25 MB.
- Offline cargo: `flatpak-cargo-generator.py Cargo.lock -o cargo-sources.json`, or a release tarball made with `cargo vendor` (as Flare does). The tarball is simpler with many git dependencies.
- Build dependencies: `protoc` (build protobuf as a module, as Flare does) and cmake; clang only with `cdsi`.
- finish-args: `--share=network --share=ipc --socket=wayland --socket=fallback-x11 --device=dri --socket=pulseaudio`. Notifications and file dialogs go through portals. Add `--talk-name=org.freedesktop.secrets` only for the host keyring fallback. The tray needs `--talk-name=org.kde.StatusNotifierWatcher`.
- Flathub rules that bite:
  - The app ID must match a domain you control. `io.gilgamezh.<App>` needs gilgamezh.io and a `.well-known` token; a GitHub-hosted project otherwise "must use" `io.github.gilgamezh.<App>`.
  - Names "must not violate any trademarks" and must not imply affiliation (a WhatsApp client "cannot have WhatsApp in its name"). Lunfa passes: it has no "Signal" in its name.
  - No network during the build. Users still get prebuilt binaries.

### macOS
- `macdeployqt lunfa.app -qmldir=qml`, Developer ID signing with the hardened runtime, `xcrun notarytool submit --wait`, `xcrun stapler staple`, then a DMG. This needs the Apple Developer Program (99 USD a year).
- Without notarization, macOS 15+ sends users to System Settings to open the app. Homebrew planned to disable casks that fail Gatekeeper from 01/09/2026.
- Build arm64 first; Intel is optional.
- Signal hotfixes need auto-update: Sparkle, or Velopack (a Rust crate plus the `vpk` .NET tool; all three OSes; delta updates).

### Windows
- `windeployqt --qmldir qml`, then MSIX with `makeappx`.
- Microsoft Store: registration has been free for individuals since 09/2025. The Store signs the MSIX for free, so no certificate is needed. Certification takes "up to three business days", which is a risk for hotfixes. Store apps also install with `winget`.
- A direct-download channel can come later: Velopack, or MSIX signed with Azure Artifact Signing (paid).

### CI (GitHub Actions)
- Linux: container `ghcr.io/flathub-infra/flatpak-github-actions:kde-6.11` with `flathub-infra/flatpak-github-actions/flatpak-builder`, producing a `.flatpak` artifact per PR. Releases go through a PR to the `flathub/<app-id>` repo.
- macOS (`macos-15`) and Windows: `jurplel/install-qt-action` (Qt 6.12 LTS), `Swatinem/rust-cache` and `arduino/setup-protoc`, then deploy, sign, notarize or pack.
- Secrets: an App Store Connect API key, the Developer ID `.p12`, and Partner Center credentials for the `msstore` CLI.
- A scheduled job builds against presage `main` daily and runs `lunfa-cli`, so Signal breakage shows up before users report it.

## 5. Storage and keyring

### Database
- Use SQLCipher, as Signal Desktop does. presage-store-sqlite already uses it through sqlx. Build it with `bundled-sqlcipher-custom-crypto` (whisperfish or boxdot rusqlite fork). That removes OpenSSL on Windows and macOS and avoids a clash with BoringSSL if you enable `cdsi`.
- Plain SQLite plus field encryption is worse: no search on encrypted fields, more code, and plaintext leaks into indexes and the WAL.
- Two schemas. Keep presage's protocol store as it is. Add Lunfa's app store (chats, messages with text, reactions, attachments, FTS5 search, unread counters), fed from backend events.
- Key: a random 256-bit data key. presage passes it as `PRAGMA key='…'`, so SQLCipher runs PBKDF2 (256,000 iterations) on every open. Upstream a raw-key (`x'…'`) option.
- Attachments: encrypt at rest with a key derived from the data key, and decrypt in memory in an async image provider. Never write plaintext temp files.

### Keyring
- Linux: `oo7`, as Flare uses. In Flatpak it gets a per-app secret from the Secret portal and keeps items in an encrypted file inside the sandbox. On the host it talks to the Secret Service. gnome-keyring and KWallet implement the portal; KeePassXC only provides `org.freedesktop.secrets`.
- macOS and Windows: `keyring-core` 1.x with `apple-native-keyring-store` or `windows-native-keyring-store` (the `keyring` crate 4.x split into these). Put both behind one `SecretStore` trait in the core.
- No keyring: passphrase mode. Argon2id(passphrase) wraps the data key into `key.wrapped`, and the app asks at start, like gurk and Whisperfish. An "unprotected key file" mode only as an explicit opt-in with a warning. Switching modes rewraps the key; the database is not re-encrypted.

### Never hang on the keyring
- Every keyring call runs off the UI thread inside `tokio::time::timeout` (5 s, or 60 s when an unlock prompt is expected).
- Linux pre-flight: does `org.freedesktop.secrets` have an owner? Does `ReadAlias("default")` return `/`? That second case is KeePassXC with no exposed group. Say it plainly: "KeePassXC exposes no group. Enable one in Database Settings → Secret Service Integration, or use a passphrase."
- Startup is a visible state machine: keyring → open DB → connect → drain queue → ready. Each step shows elapsed time, the last log line, and actions (Retry, Use passphrase, Show log). No spinner without a timeout.
- `lunfa-cli --diagnose` runs the same checks without a UI.

## Gaps and risks
- History transfer on link is the biggest UX gap against Signal Desktop. libsignal ships `message-backup`; adding the import to presage is a large but valuable upstream contribution.
- No storage-service write-back: archive, pin and mute set in Lunfa will not reach the phone.
- Calls are out of scope for v1. RingRTC needs a WebRTC build.
- Group admin needs direct libsignal-service-rs calls or upstream work.
- Signal unlinks idle linked devices, so a clear relink flow is needed (Flare 0.22.7 added one).
- Bus factor: flare-backend has one maintainer, presage a handful.

## Sources
- Repos: github.com/whisperfish/presage, github.com/whisperfish/libsignal-service-rs, github.com/signalapp/libsignal, gitlab.com/schmiddi-on-mobile/flare, gitlab.com/schmiddi-on-mobile/flare-backend, github.com/boxdot/gurk-rs, gitlab.com/whisperfish/whisperfish, github.com/KDAB/cxx-qt, code.qt.io/qt/qtbridge-rust (README, CHANGELOG).
- Qt: qt.io/blog/qt-bridges-technology-preview-rust-csharp (27/10/2026), qt.io/blog/rust-bindings-cxx-qt-vs-qt-bridge (24/11/2026), qt.io/blog/qt-6.12-released (30/09/2026).
- KDE: develop.kde.org/docs/getting-started/rust/ (CXX-Qt app and Flatpak tutorials); bugs.kde.org 466197 (KWallet Secret portal).
- Flathub: docs.flathub.org/docs/for-app-authors/requirements; manifests flathub/de.schmidhuberj.Flare, flathub/io.github.kalaksi.Lightkeeper, flathub/page.codeberg.lk108.deltatouch.
- Distribution: blogs.windows.com (free Store registration, 10/09/2025); learn.microsoft.com Store FAQ; docs.rs/velopack; docs.rs/oo7; github.com/open-source-cooperative/keyring-rs.

## Recommended v1 stack
- **Protocol**: libsignal via libsignal-service-rs, at the rev presage pins.
- **Signal client**: presage + presage-store-sqlite, driven through flare-backend (pinned rev).
- **Core**: `lunfa-core` crate: tokio on a backend thread, `Command`/`Event` channels, startup state machine.
- **App data**: SQLCipher (sqlx, custom-crypto build) with an own relational schema and FTS5.
- **Secrets**: oo7 on Linux, keyring-core native stores on macOS and Windows, passphrase fallback, timeouts everywhere.
- **UI binding**: CXX-Qt 0.10 in a thin `lunfa-qt` crate; revisit Qt Bridges at 1.0.
- **UI**: Qt Quick/QML on Qt 6.11+ (6.12 LTS on macOS and Windows); no Widgets.
- **Linux**: Flathub, `org.kde.Platform//6.11` + rust-stable, vendored cargo tarball.
- **macOS**: arm64 `.app` via macdeployqt, Developer ID + notarized DMG, Sparkle or Velopack updates.
- **Windows**: windeployqt + MSIX through the Microsoft Store (free, Store-signed), installable with winget.
- **CI**: GitHub Actions (flatpak-builder `kde-6.11` container, install-qt-action), daily canary against presage `main`.
