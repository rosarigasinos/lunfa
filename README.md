# Lunfa

A native, cross-platform Signal desktop client: Rust core, Qt 6 / QML UI, with Telegram
Desktop's speed and feel.

The name is short for *lunfardo*, the Buenos Aires slang that began as a way to talk
without being understood by outsiders.

- `WHY.md`: how it compares with Telegram Desktop and Signal Desktop, and why it should exist.
- `SPEC.md`: the design, short on purpose.
- `AGENTS.md`: the rules for writing code here, for people and AI agents.
- `CLAUDE.md`: project context for Claude (decisions, build traps, reference checkouts).
- `docs/commands.md`: every command the core accepts (generated).
- `research/`: background reports on Telegram Desktop, Signal-Desktop and the Rust/Qt stack.

Unofficial: not affiliated with Signal Messenger LLC. Licence: AGPL-3.0-only.

## Status

Milestone M0 (`SPEC.md`). Lunfa talks to Signal through presage, and `lunfa-cli link`
shows a linking QR code. Debug builds use Signal's staging (test) servers; nothing is
usable for real yet.

## Install on Arch Linux

A local pacman package, built on your machine (not on the AUR): see
[`packaging/arch/README.md`](packaging/arch/README.md) for install, update, and the
rebuild every Qt update needs.

## Build and run

Needs Rust (rustup; the toolchain is pinned in `rust-toolchain.toml`) and Qt 6.10+ with
Qt Quick (Arch: `qt6-base qt6-declarative qt6-multimedia qt6-multimedia-ffmpeg qt6-svg
qt6-wayland libpulse`), plus a colour emoji font for emoji (Arch: `noto-fonts-emoji`). For `cargo xtask test` and `cargo ci`:
`cargo-nextest` and `cargo-deny`.

The tasks are cargo aliases and `cargo xtask` commands; `cargo xtask` lists them all.

```sh
cargo build          # everything
cargo lunfa          # the desktop app
cargo cli info
echo '{"type":"ping","request_id":1}' | cargo session
cargo xtask test     # all tests
cargo smoke          # offscreen run, screenshots in target/screenshots/
cargo ci             # what CI checks on Linux
cargo cli link       # link to a Signal staging account (debug builds)
```

Building presage also needs `protoc` and clang (Arch: `protobuf clang`). On Linux, voice
notes play through ALSA, so the app also needs its headers (Arch: `alsa-lib`; Debian and
Ubuntu: `libasound2-dev`).

## Built on, and learned from

Lunfa stands on [presage](https://github.com/whisperfish/presage),
[libsignal-service-rs](https://github.com/whisperfish/libsignal-service-rs) and Signal's
[libsignal](https://github.com/signalapp/libsignal). It takes ideas, and sometimes code,
from other Signal clients: [faro](https://github.com/harababurel/faro),
[vernam](https://github.com/knpwrs/vernam), [Flare](https://gitlab.com/schmiddi-on-mobile/flare),
[gurk-rs](https://github.com/boxdot/gurk-rs) and [Whisperfish](https://github.com/whisperfish/whisperfish).
Thank you. What we reuse is listed in `NOTICE`, and the code cites the file it follows.
