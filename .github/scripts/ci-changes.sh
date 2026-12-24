#!/usr/bin/env bash
# Decide which CI jobs a change needs, from the files it touches. Prints key=value lines;
# CI appends them to $GITHUB_OUTPUT. Try it locally: .github/scripts/ci-changes.sh origin/main HEAD
#
#   code  any file that isn't prose: fmt, clippy, tests, docs, layers, Linux smoke
#   app   code outside lunfa-cli: the macOS and Windows app jobs
#   msrv  code outside lunfa-qt and xtask: the MSRV check of the core and CLI
#   deps  a manifest, the lockfile or deny.toml: cargo-deny (it also runs daily)
#
# Unknown files count as code, so a new directory is checked until someone lists it here.
# With no range, or a range git can't see (a new branch), everything runs.
set -euo pipefail

all() { printf '%s\n' code=true app=true msrv=true deps=true; exit 0; }

[ $# -eq 2 ] || all
base=$1 head=$2
[ "$base" = 0000000000000000000000000000000000000000 ] && all
git cat-file -e "$base^{commit}" 2>/dev/null || all

code=false app=false msrv=false deps=false
while IFS= read -r f; do
  case $f in
    .github/workflows/ci.yml | .github/scripts/*) all ;; # CI itself changed
    deny.toml) deps=true; continue ;;
    docs/commands.md) ;; # generated from the command registry: `cargo xtask docs --check` covers it
    *.md | research/* | docs/* | LICENSE | NOTICE | .github/workflows/dev-build.yml | .github/workflows/macos-main.yml) continue ;;
  esac
  code=true
  case $f in crates/lunfa-cli/*) ;; *) app=true ;; esac
  case $f in crates/lunfa-qt/* | xtask/*) ;; *) msrv=true ;; esac
  case $f in Cargo.lock | Cargo.toml | */Cargo.toml) deps=true ;; esac
done < <(git diff --name-only --no-renames "$base" "$head")

printf '%s\n' "code=$code" "app=$app" "msrv=$msrv" "deps=$deps"
