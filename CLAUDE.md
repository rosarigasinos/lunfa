# Lunfa: instructions for Claude

Lunfa is a native, cross-platform Signal desktop client, written by Nico (gilgamezh):
- A Rust core and a Qt 6 / QML UI.
- Telegram Desktop's speed and feel, Signal's security.
- Features neither app has: multiple accounts, scheduled sends, first-class search,
  local backups, voice-to-text, and an MCP server for your own AI agents.

The name is short for *lunfardo*, the Buenos Aires slang that began as a private code.
Never put "Signal" or a translation of it in the app's name (see the LibreSignal precedent in
`research/signal-desktop.md`).

**Status (07/12/2026):** M0 is nearly done on staging: link, send and receive text,
chats and history, mark read, and a Link & Sync spike. **The tasks and the plan are
GitHub issues** (https://github.com/rosarigasinos/lunfa/issues, by milestone and label;
how to use them is in `AGENTS.md`, "Teams"). **Rules for any agent are in `AGENTS.md`**;
this file adds the Claude-specific parts.

## How Nico wants to run this

- **Build it himself first, learn, iterate.** Then share with a few friends, then open
  it up slowly.
- **The repo will be public from the start** so anyone can look, but it isn't promoted
  or announced yet.
- No outreach to other projects for now. The coordination ideas are parked:
  - talk to faro's and vernam's authors;
  - a presage Discussion about shared backend work.
  Don't propose them unless Nico asks.
- This repo is where the work happens. Nico's personal wiki (Memento,
  `~/memento`) keeps only a pointer and life-level notes (the project page
  `signal-desktop-qt`). **Don't write to `~/memento` from here.**

## Read these first

| File | What it holds |
|---|---|
| `SPEC.md` | **The design.** Goal, non-goals, principles, architecture, storage, history import and backups, search, scheduled and quiet sends, voice-to-text and AI, MCP and its safety layer, startup, packaging, milestones M0–M4, targets, rules toward Signal, open decisions. Keep it short; update it when a decision changes. |
| `WHY.md` | The pitch: comparison tables against Telegram Desktop and Signal Desktop, what Lunfa adds, where it will be behind. |
| `research/rust-best-practices.md` | **Rust MUST rules** for this workspace (checked against live docs on 05/12/2026): workspace lints block, CI checklist, presage build traps, "Top 15 MUST rules". |
| `research/qt-bridges-best-practices.md` | How to build with Qt Bridges 0.4.1: setup, QObjects, list models, threading, crash risks, packaging; "Top 10 rules". |
| `research/llm-built-apps.md` | Lessons from ArtCraft, apps built mostly by Claude agents: the guardrails to copy, and what went wrong. |
| `research/signal-clients.md` | Survey of ~25 other Signal clients (05/12/2026), with faro and vernam in depth. Check here before building something someone else already solved. |
| `research/signal-desktop.md` | How the official desktop app works: storage, Link & Sync, sync messages, backups. |
| `research/link-and-sync.md` | Link & Sync on presage: the flow, the archive's format and crypto, faro's version, the M0 spike, and where history should live (D5). |
| `research/telegram-desktop.md` | How Telegram Desktop gets its speed and feel. |
| `research/rust-qt-signal-stack.md` | The Signal stack (libsignal, libsignal-service-rs, presage) and the Rust-Qt binding options. |
| `research/video/` | Transcript of Qt's Qt Bridges tutorial video (02/11/2026). |

## Decisions made (don't reopen without Nico)

- **Rust + Qt 6 / QML.** "QML draws, Rust thinks": all logic is in Rust, and QML only
  draws.
- **Qt binding: Qt Bridges, for now** (D1). Nico chose it over CXX-Qt on 05/12/2026,
  knowing its gaps:
  - List models insert one row at a time: use a windowed model backed by the
    database.
  - No image providers: pass `data:` URLs from memory, and never write decrypted
    files to disk.
  - Only a few types can cross into QML.
  - A panic in a slot can abort the app: no `unwrap` in slots, and errors go to QML
    as signals.
  Only `lunfa-qt` knows the binding, so switching later touches one crate.
- **Backend: presage directly** (D2, 06/12/2026), pinned by git rev from Lunfa's fork, behind the
  `Backend` trait in `lunfa-core` and implemented only in `lunfa-presage`. Never
  reimplement the Signal protocol.
  - Copy from faro, vernam, Flare and gurk whatever works, and credit it.
  - Patches: Lunfa's forks `rosarigasinos/presage` and `rosarigasinos/libsignal-service-rs`
    (pinned since 25/12/2026, upload progress). Carry them at every bump as
    `docs/forks.md` says. Vendor into `vendor/` only on the triggers in `SPEC.md` (D2).
- **Servers:** debug builds use Signal's **staging** servers by default; release builds
  use production. Each server has its own data directory, guarded by a marker file.
  A production account links only in a release build, after its owner turns on
  `set_production_link` (off by default; Nico, 27/12/2026). Debug builds, tests and
  agents stay on staging.
- **License: AGPL-3.0-only** (libsignal requires AGPL; `-only` matches presage, decided
  05/12/2026).
  - No CLA or copyright assignment, ever, so the project can't be closed later.
  - Contributions use a DCO (`Signed-off-by`).
- **Packaging:**
  - Install must be instant everywhere, with no compiling.
  - Flatpak first, and **AUR always** (`lunfa-desktop`, `-bin`, `-git`).
  - CI builds for Linux, Windows and macOS.
  - macOS needs the $99/yr Apple Developer Program, for notarization.
- **MCP server with an AI-safety layer:**
  - One policy engine in `lunfa-core` that every call goes through.
  - **Deny by default:** chats are granted one at a time.
  - Roles: `reader` (the default), `drafter`, `sender`.
  - Send budgets, read caps, expiring grants and a taint check.
  - Audit log and kill switch; local transport only.
  - v1 ships `reader` and `drafter`.
  - Details are in `SPEC.md`.
- **No quiet sends for now** (D4, Nico, 25/12/2026). Signal has no "send without
  sound" flag, and `urgent=false` only delays the notification. Wait until Signal adds a
  real one (#40, Later).
- **Name: Lunfa.** The EUIPO/USPTO trademark search is still to do (classes 9, 38
  and 42).
- **App id: `io.github.rosarigasinos.Lunfa`** (D3, Nico, 23/12/2026). Flathub accepts
  `io.github.<owner>.<Name>` for a GitHub-hosted project, with no domain to buy. It names
  the `.desktop` file and icon (`packaging/linux/`), the Wayland app id, the
  `desktop-entry` hint on notifications and the Windows AppUserModelID. In code it is
  `APP_ID` in `crates/lunfa-qt/src/identity.rs`. Data directories and the keyring
  service stay `lunfa`.

## Open decisions (in `SPEC.md`)

- **D5:** where Link & Sync history is imported: presage's store, or Lunfa's app
  database (M1). See `research/link-and-sync.md`.

## Milestones (full list in `SPEC.md`)

- **M0, spike, next:**
  - `lunfa-cli` links by QR code, receives and sends text, and downloads and parses
    a Link & Sync archive (the riskiest v1 piece).
  - The Qt app builds and runs in CI on all three OSes. Packaging waits for the first
    beta (Nico, 06/12/2026).
- M1 read, M2 write, M3 history and backups, M4 ship.

## Architecture in one breath

```
crates/lunfa-core   Rust only, no Qt, no presage: commands, Backend trait, servers and data dirs, accounts, app database, keyring, startup, MCP policy
crates/lunfa-presage  the only crate that knows presage: PresageBackend
crates/lunfa-cli    headless client on the core: link, send, receive, import, backup, --diagnose, mcp
crates/lunfa-qt     the only crate that knows the Qt binding: facade objects and models
crates/lunfa-qt/src/qml/  the UI (inside the crate: qtbridge's include_bytes_qml! resolves
                    paths from the source file and can't embed ../ paths)
xtask               cargo xtask ci | test | doc | msrv | layers | docs [--check] | smoke
```

- **Core API:** the core talks Commands in, Events out. There's one `Account` per
  Signal account, with an identity map and change flags flushed once per frame.
- **Everything the UI can do, `lunfa-cli` can do too.** That's how agents and CI test
  behaviour without clicking (the lesson from ArtCraft).
- **Enforced by CI,** not just by these docs: no Qt or Signal crates in `lunfa-core`,
  only `lunfa-qt` touches the binding, and only `lunfa-presage` touches presage.

## Build traps you will hit (from `research/rust-best-practices.md`)

- **Copy presage's `[patch.crates-io]` entries into the root `Cargo.toml`:**
  - the whisperfish fork of `libsqlite3-sys`, for SQLCipher. Without it, the SQLCipher
    build breaks.
  - Not `quickcheck_async`: it's only for presage's own tests, and Cargo warns that
    it's unused (and `CARGO_BUILD_WARNINGS=deny` turns that into a failure).
  Cargo ignores a dependency's patches, so they must be copied.
- **Set `[profile.dev.package.libcrux-ml-kem] opt-level = 3`.** Without it, PQXDH
  decryption overflows the stack in debug builds.
- **`rust-version` must be at least 1.95.0** (06/12/2026): presage declares none, but
  since 28/11/2026 it uses `if let` guards (stable in 1.95). sqlx 0.9 needs 1.94 and
  libsignal 1.93.1. presage tracks recent stable, so expect to raise it again. Use edition 2024,
  resolver 3, and `publish = false` on every crate.
- **presage is `!Send` in places,** so run its `Manager` on a dedicated thread inside a
  tokio `LocalSet`. faro does the same (its D30/D39).
- **Fail CI on warnings with `CARGO_BUILD_WARNINGS=deny`** (Cargo 1.97+), not
  `-D warnings`, which breaks build caches.
- **presage's crates compile `.proto` files,** so the build needs `protoc` (CI installs
  it on every job).
- **Windows has no crypto library for SQLCipher:** `lunfa-presage` turns on
  `bundled-sqlcipher-vendored-openssl` there. Linux uses the system libcrypto, macOS
  CommonCrypto.
- **MSVC prints `LNK4099` for the vendored OpenSSL** (its static library has no PDB).
  It's harmless, but `CARGO_BUILD_WARNINGS=deny` fails on it, so `.cargo/config.toml`
  passes `/IGNORE:4099` to the MSVC linker, and only that warning.
- **Qt Bridges needs Qt 6.10+ and compiles against Qt's private headers,** so ship
  each build with the exact Qt it was built against.

## Nico's machine

- **Arch Linux.**
- **Installed:**
  - rustc 1.100.1 (rustup, stable default)
  - Qt 6.12.1 (`qt6-base`)
  - protobuf 36.1
  - cmake 4.5.1
- **Also installed:** clang (libsignal and SQLCipher need it).
- **Also installed:** `cargo-nextest`, `cargo-deny`.
- **Also installed:** the 1.95.0 toolchain (rustup, since 06/12/2026), so `cargo xtask msrv`
  runs locally too.
- **Ask Nico before installing anything.**
- **Keyring: KeePassXC acts as the Secret Service.** Flare hung forever at "Preparing
  to receive messages" until a group was exposed to Secret Service, because Flare's
  keyring calls have no timeout. Hence the spec's rules:
  - a timeout on every keyring call;
  - a visible startup state machine;
  - a KeePassXC pre-flight check and `lunfa-cli --diagnose`.

## Reference checkouts in `~/code` (read-only, never commit there)

| Checkout | Why it's useful | Read at |
|---|---|---|
| `presage`, `libsignal-service-rs` | Our backend | 529da9b, bd40cb4 |
| `flare`, `flare-backend` | GTK client on presage, and its UI-independent backend | e28f5aa, f1e410b |
| `faro` | Rust TUI on presage (harababurel). **Has history import at link time** (`crates/faro-presage/src/transfer.rs`, its D164), an allow-list guard (D62), and a lenient `backup.proto` decoder | 80662a2 |
| `vernam` | Rust + GPUI desktop client (knpwrs), macOS only. **Closest to Lunfa:** calls via RingRTC, stories, Link & Sync, Storage Service write-back, multiple accounts, scheduled messages, vendored and patched presage | 671cd81 |
| `gurk-rs`, `whisperfish` | TUI client on presage; Qt5/QML + Rust client for Sailfish | 2530ba1, c8c7577 |
| `Signal-Desktop` | The official app: the reference for behaviour | c1bd1e3 |
| `tdesktop` | Telegram Desktop: the reference for UX and architecture | df09f14 |
| `qtbridge-rust`, `cxx-qt` | The two Qt bindings | b6c0d91, 9d542a1 |

Everything here is AGPL or compatible, so Lunfa may learn from and reuse it.
- **Credit what you reuse.** Keep the original copyright notice and add a line to
  `NOTICE`/`THIRD_PARTY_NOTICES`.
- **Cite the file you followed in the code,** as vernam does.

## Rules for working in this repo (agents included)

They live in **`AGENTS.md`**: read it before writing code.

## Everyday commands

No Makefile: the tasks are cargo aliases (`.cargo/config.toml`) and `cargo xtask`
commands, and `cargo xtask` lists them all. The ones you'll use: `cargo build`,
`cargo lunfa` / `cargo lunfa-dev` (QML from disk) / `cargo lunfa-demo`, `cargo xtask test`,
`cargo lint`, `cargo smoke` (offscreen run + screenshots in `target/screenshots/`),
`cargo ci` (the Linux CI checks). Drive the core headless with `cargo cli info` or
`echo '{"type":"ping","request_id":1}' | cargo session`.
Qt logs go to journald when stderr isn't a terminal: set `QT_FORCE_STDERR_LOGGING=1`
to see QML warnings (the smoke check does).

## Git and conventions

- Remote: the GitHub repo `rosarigasinos/lunfa`, **public since 06/12/2026** (not
  announced yet). It moved from `gilgamezh/lunfa` to the `rosarigasinos` organisation
  on 14/12/2026 to get a merge queue; the old URL redirects. Work on a branch and push
  it; Nico puts PRs in the merge queue, which merges them to `main`. Don't merge `main`
  into your branch just to stay current (see `AGENTS.md`).
- **Stage by path, never `git add -A`.**
- **Commits:** one logical change each, with an imperative subject. End with the
  attribution lines the session provides.
- **Identifiers:**
  - the app id is `io.github.rosarigasinos.Lunfa`; ids derived from it (test builds,
    helpers) add a part after it, as `io.github.rosarigasinos.Lunfa.Test`;
  - user agents, signing-key CNs and config keys use `lunfa` or `gilgamezh`.
  **Never derive an id from Nico's real name or email domain.**
- **Dates:** `DD/MM/YYYY` in docs.
- **Docs style:** plain English, short sentences, tables for comparisons.
  **Keep `SPEC.md` short**; detail goes in `research/` or `docs/`.
- **Never buy anything or confirm a payment,** including the Apple Developer fee and
  domains. Prepare it; Nico pays.

## Toward Signal

- **Lunfa is unofficial and says so:** not affiliated with Signal Messenger LLC.
- **Its own name, icon and user agent.** Never "Signal" in the name.
- **Never send Lunfa users to Signal's support.** Lunfa has its own issue tracker.
- **Follow Signal's server rules:** no spam tooling, no bulk sends, respect rate
  limits. The MCP limits exist partly for this.
