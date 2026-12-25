# Lunfa's forks of presage and libsignal-service-rs

Lunfa pins presage by git rev (`SPEC.md`, D2). Since 25/12/2026 it pins it from its own
forks, because one feature needs small patches that upstream doesn't have yet.

| Fork | Upstream | Base rev (upstream) | Lunfa pins | Patches |
|---|---|---|---|---|
| [rosarigasinos/presage](https://github.com/rosarigasinos/presage) | whisperfish/presage | `529da9b` | `d63cb73` | 1 |
| [rosarigasinos/libsignal-service-rs](https://github.com/rosarigasinos/libsignal-service-rs) | whisperfish/libsignal-service-rs | `bd40cb4` | `516ff48` | 1 |

Today both commits sit on the forks' `claude/project-thread-wd1vg1` branch. Copy them to
a `lunfa/<date>` branch (step 2 below) the first time a bump touches them.

The base revs are the ones upstream presage pins: libsignal-service-rs's base is the rev
in presage's `presage/Cargo.toml`. Lunfa's root `Cargo.toml` points `presage` and
`presage-store-sqlite` at the presage fork, and swaps libsignal-service-rs for its fork
with `[patch."https://github.com/whisperfish/libsignal-service-rs"]`. presage's own
`Cargo.toml` is left untouched, so the presage patch stays small. `deny.toml` allows
exactly these two fork URLs.

Nico chose forks over vendoring on 25/12/2026, knowing it means carrying the patches at
every upstream bump.

## The patches

| # | Fork | Commit | What it does | Lunfa uses it in | Drop it when |
|---|---|---|---|---|---|
| 1 | libsignal-service-rs | `516ff48` "Report attachment upload progress" | `MessageSender::upload_attachment_with_progress` and `push_service::UploadProgress`: an optional callback hears the encrypted bytes handed to the HTTP client so far, and the upload's total. CDN2/CDN3 bodies stream in 64 KiB pieces only when a callback is given. `upload_attachment` is unchanged. Has a unit test (`push_service::cdn::tests`). | `lunfa-presage/src/send_files.rs` | upstream has an upload progress hook |
| 2 | presage | `d63cb73` "Add Manager::upload_attachment_with_progress" | Passes the callback through `Manager`. Needs patch 1. | `lunfa-presage/src/send_files.rs` | upstream presage exposes it, or exposes `new_message_sender` |

Lunfa's side of both is upload progress for sent files (#35): `Event::UploadProgress`.
The research is in `research/upload-progress.md`.

## Bumping presage

Do this whenever Lunfa wants a newer upstream presage.

1. Pick the new upstream presage rev `P`. Read the libsignal-service-rs rev `L` that
   `presage/Cargo.toml` pins at `P`.
2. libsignal-service-rs fork, in a checkout with both remotes:
   ```sh
   git fetch upstream            # https://github.com/whisperfish/libsignal-service-rs
   git checkout -b lunfa/<date> L
   git cherry-pick 516ff48       # every patch in the table, in order
   cargo test --lib push_service::cdn
   git push origin lunfa/<date>
   ```
   On a conflict, redo the patch by hand: it only touches `src/push_service/cdn.rs` and
   `src/sender.rs`. If upstream changed the upload path a lot, check that the callback is
   still called from the body that goes on the network, not from the copy into memory.
3. presage fork, the same way: branch from `P`, cherry-pick `d63cb73`, then check it
   builds against the patched libsignal-service-rs. Add to presage's root `Cargo.toml`,
   for the check only (don't commit it):
   ```toml
   [patch."https://github.com/whisperfish/libsignal-service-rs"]
   libsignal-service = { path = "../libsignal-service-rs" }
   ```
   and run `cargo check -p presage`. Push the branch.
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
