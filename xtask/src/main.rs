//! Lunfa's developer tasks: `cargo xtask <task>`, or the short aliases in
//! `.cargo/config.toml` (`cargo ci`, `cargo smoke`, ...). `cargo xtask` lists them.
//!
//! - `ci`: everything the Linux CI checks job runs, plus cargo-deny, in CI's order.
//! - `test`: all tests with nextest, then the doctests (nextest doesn't run them).
//! - `doc`: the API docs, with rustdoc warnings as errors.
//! - `msrv`: checks that lunfa-core and lunfa-cli build on the workspace's `rust-version`.
//! - `layers`: the architecture rules from CLAUDE.md, checked on the real dependency graph.
//! - `docs [--check]`: writes (or checks) `docs/commands.md` from the command registry.
//! - `smoke [--screenshot PATH] [--demo]`: runs the Qt app offscreen, saves a screenshot and
//!   fails on any QML warning or error. `--demo` runs it on demo data with a chat open, so
//!   the chat list and message delegates are drawn too, then once per row of `DEMO_RUNS`
//!   (`*-<name>.png`): a failed send, attachments, the startup screen and more. `--exe
//!   PATH` runs a given binary (a bundled app) instead of building one; `--native` uses
//!   the real window system.
//!   Every screenshot also fails on a black square of 16x16 px or more: nothing in the
//!   design is black, but a control the style couldn't draw is (#113).
//! - `keyring-matrix [--exe PATH]`: the keyring setups people run (#80), checked through
//!   `lunfa-cli --diagnose`. On Linux each runs in a throwaway D-Bus session; on macOS
//!   and Windows (CI only) it checks the Keychain or Credential Manager.

mod keyring;

use std::collections::{HashMap, HashSet};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use cargo_metadata::{DependencyKind, Metadata, MetadataCommand, PackageId};
use clap::{Parser, Subcommand};

/// The aliases in `.cargo/config.toml`, shown under `cargo xtask --help`.
const ALIASES: &str = "\
Aliases (.cargo/config.toml):
  cargo lunfa         Run the desktop app
  cargo lunfa-dev     Run the app with QML loaded from disk (edit QML without rebuilding)
  cargo lunfa-demo    Same, on demo data (no network): the UI team's loop
  cargo cli ARGS      Run lunfa-cli, e.g. `cargo cli info`
  cargo session       Interactive JSON-lines session (docs/commands.md)
  cargo lint          Clippy, warnings are errors
  cargo smoke         Both smoke runs (presage, then demo); screenshots in target/screenshots/
  cargo ci            Same as `cargo xtask ci`

Plain cargo: `cargo build`, `cargo test`, `cargo fmt --all`, `cargo deny check`, `cargo clean`.";

#[derive(Debug, Parser)]
#[command(name = "xtask", arg_required_else_help = true, after_help = ALIASES)]
struct Cli {
    #[command(subcommand)]
    task: Task,
}

#[derive(Debug, Subcommand)]
enum Task {
    /// Everything the Linux CI checks job runs, plus cargo-deny: fmt, clippy, tests, API
    /// docs, cargo-deny, layers, docs/commands.md, both smoke runs and, on Linux, the
    /// keyring matrix. Stops at the first failure.
    Ci,
    /// All tests with nextest, then the doctests.
    Test,
    /// Build the API docs, warnings are errors.
    Doc,
    /// Check that lunfa-core and lunfa-cli build on the minimum Rust version (the
    /// workspace's `rust-version`; install it with rustup first).
    Msrv,
    /// Check the layer rules: no Qt or Signal crates in lunfa-core, only lunfa-qt uses the
    /// binding, only lunfa-presage uses presage, and no build that ships can reach a mock
    /// server (libsignal-service's `test-servers` feature).
    Layers,
    /// Run Lunfa end to end against Signal's mock server (crates/lunfa-presage/tests/
    /// mock_server.rs): link, send and receive with faults injected. Needs Node 22+ and
    /// npm; installs the harness's packages first (npm ci) when they're missing. Leaves
    /// out the soak.
    Mock,
    /// The nightly soak on the mock server: both ways through bad networks and kills, for
    /// `LUNFA_SOAK_MINUTES` (default 1). Needs what `mock` needs.
    Soak,
    /// Generate docs/commands.md from the command registry.
    Docs {
        /// Fail if the file is out of date instead of writing it.
        #[arg(long)]
        check: bool,
    },
    /// Build and run the app offscreen; fail on QML warnings or a missing screenshot.
    Smoke {
        /// Where to save the screenshot.
        #[arg(long, default_value = DEFAULT_SHOT)]
        screenshot: PathBuf,
        /// Run on demo data (`--backend demo`) with a chat open, instead of presage on an
        /// empty staging directory. A second run sends a message that fails and saves
        /// `<name>-failed-send.png` next to the screenshot.
        #[arg(long, conflicts_with = "both")]
        demo: bool,
        /// Run twice: on presage, then on demo data, saving `<name>-demo.png` next to the
        /// screenshot (what `cargo smoke` does).
        #[arg(long)]
        both: bool,
        /// Run this binary (for example inside a bundled app) instead of building one.
        #[arg(long, value_name = "PATH")]
        exe: Option<PathBuf>,
        /// Use the platform's real window system instead of the offscreen one (needs a
        /// desktop session, as CI's macOS and Windows runners have).
        #[arg(long)]
        native: bool,
    },
    /// Run `lunfa-cli --diagnose` under each keyring setup from #80 and check what it
    /// says. Linux: no Secret Service, GNOME Keyring unlocked, no default collection,
    /// keyring switched under existing data (needs dbus-run-session and
    /// gnome-keyring-daemon). macOS and Windows, only where `CI` is set: the Keychain or
    /// Credential Manager answers with no prompt and keeps a key.
    KeyringMatrix {
        /// Use this lunfa-cli instead of building one.
        #[arg(long, value_name = "PATH")]
        exe: Option<PathBuf>,
    },
}

/// The chat `smoke --demo` opens: the one with 300 messages.
const DEMO_SMOKE_CHAT: &str = "chat-ana";
/// The demo chat with attachments (#33), and a picture in it to open in the viewer.
const DEMO_ATTACHMENT_CHAT: &str = "chat-sofia";
const DEMO_PICTURE: &str = "chat-sofia-0000/sofia-sunset";
/// A video in that chat, to play in the video viewer (#237).
const DEMO_VIDEO: &str = "chat-sofia-0006/sofia-video";

/// Crates that mean "Qt" or "the binding".
const QT_CRATES: &[&str] = &[
    "qtbridge",
    "cxx-qt",
    "cxx-qt-lib",
    "cxx-qt-build",
    "cxx",
    "qt-build-utils",
];
/// The only crate allowed to depend on the binding.
const BINDING_CRATE: &str = "lunfa-qt";
/// Crates that mean "Signal" (presage and what it brings: libsignal, zkgroup).
const SIGNAL_CRATES: &[&str] = &[
    "presage",
    "presage-store-sqlite",
    "libsignal-service",
    "libsignal-protocol",
    "libsignal-core",
    "libsignal-net",
    "zkgroup",
];
// libsqlite3-sys is not on that list: it's SQLite (SQLCipher through whisperfish's fork,
// patched in the root Cargo.toml), and lunfa-core owns the app database (CLAUDE.md,
// "Architecture"; #28). presage's own store, presage-store-sqlite, stays banned.
/// The only crate allowed to depend on presage.
const BACKEND_CRATE: &str = "lunfa-presage";

fn main() -> ExitCode {
    let cli = Cli::parse();
    let result = match cli.task {
        Task::Ci => ci(),
        Task::Test => test(),
        Task::Doc => doc(),
        Task::Msrv => msrv(),
        Task::Layers => layers(),
        Task::Mock => mock("not test(/^soak_/)"),
        Task::Soak => mock("test(/^soak_/)"),
        Task::Docs { check } => docs(check),
        Task::Smoke {
            screenshot,
            demo,
            both,
            exe,
            native,
        } => {
            if both {
                smoke_both(&screenshot, exe.as_deref(), native)
            } else {
                smoke(&screenshot, demo, exe.as_deref(), native)
            }
        }
        Task::KeyringMatrix { exe } => keyring_matrix(exe),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            let _ = writeln!(std::io::stderr(), "xtask: {err:#}");
            ExitCode::FAILURE
        }
    }
}

fn keyring_matrix(exe: Option<PathBuf>) -> Result<()> {
    let cli = match exe {
        Some(exe) => exe,
        None => {
            say("building lunfa-cli");
            let status = Command::new(env!("CARGO"))
                .args(["build", "-q", "-p", "lunfa-cli"])
                .current_dir(workspace_root()?)
                .status()
                .context("running cargo build")?;
            if !status.success() {
                bail!("building lunfa-cli failed");
            }
            workspace_root()?.join(format!(
                "target/debug/lunfa-cli{}",
                std::env::consts::EXE_SUFFIX
            ))
        }
    };
    keyring::matrix(&cli)
}

fn say(line: &str) {
    let _ = writeln!(std::io::stdout(), "{line}");
}

fn workspace_root() -> Result<PathBuf> {
    let meta = MetadataCommand::new()
        .no_deps()
        .exec()
        .context("cargo metadata failed")?;
    Ok(meta.workspace_root.into_std_path_buf())
}

// ---------------------------------------------------------------- ci, test, doc, msrv

/// The default screenshot path, as in `smoke`'s `--screenshot`.
const DEFAULT_SHOT: &str = "target/screenshots/lunfa.png";

fn ci() -> Result<()> {
    run_cargo(&["fmt", "--all", "--check"], &[])?;
    run_cargo(
        &[
            "clippy",
            "--workspace",
            "--all-targets",
            "--all-features",
            "--locked",
        ],
        &[],
    )?;
    test()?;
    doc()?;
    need_tool("deny", "cargo-deny")?;
    run_cargo(&["deny", "--locked", "check"], &[])?;
    layers()?;
    docs(true)?;
    smoke_both(Path::new(DEFAULT_SHOT), None, false)?;
    // Linux only, as in CI: the keyring setups need D-Bus and GNOME Keyring.
    if cfg!(target_os = "linux") {
        keyring_matrix(None)?;
    }
    say("ci: ok");
    Ok(())
}

fn test() -> Result<()> {
    need_tool("nextest", "cargo-nextest")?;
    run_cargo(
        &[
            "nextest",
            "run",
            "--workspace",
            "--locked",
            "--no-tests=fail",
        ],
        &[],
    )?;
    run_cargo(&["test", "--workspace", "--locked", "--doc"], &[])
}

fn doc() -> Result<()> {
    run_cargo(
        &["doc", "--workspace", "--no-deps", "--locked"],
        &[("RUSTDOCFLAGS", "-D warnings")],
    )
}

fn msrv() -> Result<()> {
    let meta = MetadataCommand::new()
        .no_deps()
        .exec()
        .context("cargo metadata failed")?;
    let version = meta
        .packages
        .iter()
        .find(|p| p.name.as_str() == "lunfa-core")
        .and_then(|p| p.rust_version.as_ref())
        .context("lunfa-core declares no rust-version")?
        .to_string();
    say(&format!(
        "msrv: checking lunfa-core and lunfa-cli on Rust {version}"
    ));
    // Through rustup: the `cargo` this task runs under is the pinned toolchain's own
    // binary, which can't switch toolchains.
    let status = Command::new("rustup")
        .args(["run", &version, "cargo", "check", "--locked"])
        .args(["--package", "lunfa-core", "--package", "lunfa-cli"])
        .current_dir(&meta.workspace_root)
        .envs(check_env())
        .status()
        .context("could not run rustup")?;
    if !status.success() {
        bail!(
            "the MSRV check failed. If Rust {version} is missing, install it with: \
             rustup toolchain install {version} --profile minimal"
        );
    }
    Ok(())
}

/// What the checks need unless the caller set it: warnings fail the build, and snapshot
/// tests never rewrite their snapshots.
fn check_env() -> Vec<(&'static str, &'static str)> {
    [("CARGO_BUILD_WARNINGS", "deny"), ("INSTA_UPDATE", "no")]
        .into_iter()
        .filter(|(key, _)| std::env::var_os(key).is_none())
        .collect()
}

/// Runs `cargo <args>` at the workspace root with [`check_env`] and `extra_env`.
fn run_cargo(args: &[&str], extra_env: &[(&str, &str)]) -> Result<()> {
    say(&format!("+ cargo {}", args.join(" ")));
    let status = Command::new(env_cargo())
        .args(args)
        .current_dir(workspace_root()?)
        .envs(check_env())
        .envs(extra_env.iter().copied())
        .status()
        .with_context(|| format!("could not run cargo {}", args.join(" ")))?;
    if !status.success() {
        bail!("`cargo {}` failed", args.join(" "));
    }
    Ok(())
}

/// Fails with an install hint unless `cargo <sub>` (from `package`) is installed.
fn need_tool(sub: &str, package: &str) -> Result<()> {
    let found = Command::new(env_cargo())
        .args([sub, "--version"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success());
    if !found {
        bail!(
            "{package} is missing. Install it with your package manager (Arch: \
             sudo pacman -S {package}) or: cargo install --locked {package}"
        );
    }
    Ok(())
}

// ---------------------------------------------------------------- layers

/// Where the mock server's harness lives (tests/mock_server.rs runs it).
const MOCK_HARNESS: &str = "crates/lunfa-presage/tests/mock-server";

/// Runs the mock server tests that `filter` (a nextest filterset) picks.
fn mock(filter: &str) -> Result<()> {
    need_tool("nextest", "cargo-nextest")?;
    let root = workspace_root()?;
    let harness = root.join(MOCK_HARNESS);
    // The mock server uses Promise.withResolvers: Node 22 or newer.
    let node = Command::new("node").arg("--version").output();
    let major = node
        .as_ref()
        .ok()
        .filter(|out| out.status.success())
        .and_then(|out| {
            let version = String::from_utf8_lossy(&out.stdout)
                .trim()
                .trim_start_matches('v')
                .to_owned();
            version.split('.').next()?.parse::<u32>().ok()
        });
    match major {
        Some(major) if major >= 22 => {}
        Some(major) => bail!("the mock server needs Node 22 or newer; this is Node {major}"),
        None => {
            bail!("node is missing: install Node.js 22 or newer (Arch: sudo pacman -S nodejs npm)")
        }
    }
    let installed = harness.join("node_modules/.package-lock.json");
    let lock = harness.join("package-lock.json");
    let stale = match (std::fs::metadata(&installed), std::fs::metadata(&lock)) {
        (Ok(have), Ok(want)) => have.modified()? < want.modified()?,
        _ => true,
    };
    if stale {
        // Twice: a registry hiccup shouldn't fail CI.
        let mut installed = false;
        for attempt in 1..=2 {
            say(&format!(
                "+ npm ci --prefix {MOCK_HARNESS} (attempt {attempt})"
            ));
            let status = Command::new("npm")
                .args(["ci", "--no-audit", "--no-fund", "--prefix"])
                .arg(&harness)
                .status()
                .context("could not run npm")?;
            if status.success() {
                installed = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_secs(15));
        }
        if !installed {
            bail!("`npm ci` failed twice in {MOCK_HARNESS}");
        }
    }
    run_cargo(
        &[
            "nextest",
            "run",
            "--locked",
            "--package",
            "lunfa-presage",
            "--test",
            "mock_server",
            "--run-ignored",
            "only",
            "--no-tests=fail",
            "-E",
            filter,
        ],
        &[],
    )
}

fn layers() -> Result<()> {
    let meta = MetadataCommand::new()
        .exec()
        .context("cargo metadata failed")?;
    let mut violations = layer_violations(&meta);
    violations.extend(test_servers_shipped()?);
    violations.extend(test_servers_called_outside_tests(
        &workspace_root()?.join("crates"),
    )?);
    if violations.is_empty() {
        say(
            "layers: ok (no Qt or Signal crates in lunfa-core; only lunfa-qt depends on the \
             binding; only lunfa-presage depends on presage; no mock servers outside tests)",
        );
        Ok(())
    } else {
        for v in &violations {
            let _ = writeln!(std::io::stderr(), "layers: {v}");
        }
        bail!("{} layer rule(s) broken", violations.len())
    }
}

/// libsignal-service's `test-servers` feature sends Staging to a test's own server. Only
/// lunfa-presage's tests may turn it on (a dev-dependency): this resolves the features of
/// everything without dev-dependencies, as a build that ships does, on every platform.
fn test_servers_shipped() -> Result<Vec<String>> {
    let args = [
        "tree",
        "--workspace",
        "--locked",
        "--target",
        "all",
        "--edges",
        "no-dev",
        "--invert",
        "libsignal-service",
        "--depth",
        "0",
        "--format",
        "{p} {f}",
    ];
    let out = Command::new(env_cargo())
        .args(args)
        .current_dir(workspace_root()?)
        .output()
        .context("could not run cargo tree")?;
    if !out.status.success() {
        bail!(
            "`cargo {}` failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr)
        );
    }
    let tree = String::from_utf8_lossy(&out.stdout);
    Ok(tree
        .lines()
        .filter(|line| {
            line.split([' ', ','])
                .any(|feature| feature == "test-servers")
        })
        .map(|line| format!("a build that ships turns on libsignal-service's test-servers: {line}"))
        .collect())
}

/// Even compiled in, the mock server switch does nothing until something calls
/// `use_test_servers`: only files under a crate's `tests/` may.
fn test_servers_called_outside_tests(dir: &Path) -> Result<Vec<String>> {
    let mut found = Vec::new();
    for entry in
        std::fs::read_dir(dir).with_context(|| format!("could not read {}", dir.display()))?
    {
        let path = entry?.path();
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or_default();
        if path.is_dir() {
            if name != "tests" && name != "node_modules" && name != "target" {
                found.extend(test_servers_called_outside_tests(&path)?);
            }
        } else if name.ends_with(".rs")
            && std::fs::read_to_string(&path)
                .with_context(|| format!("could not read {}", path.display()))?
                .contains("use_test_servers")
        {
            found.push(format!(
                "{} calls use_test_servers: only tests/ may point Lunfa at a mock server",
                path.display()
            ));
        }
    }
    Ok(found)
}

fn layer_violations(meta: &Metadata) -> Vec<String> {
    let Some(resolve) = &meta.resolve else {
        return vec!["cargo metadata returned no dependency graph".to_owned()];
    };
    let names: HashMap<&PackageId, &str> = meta
        .packages
        .iter()
        .map(|p| (&p.id, p.name.as_str()))
        .collect();
    // Normal and build dependencies only: what ends up in the shipped binary.
    let deps: HashMap<&PackageId, Vec<&PackageId>> = resolve
        .nodes
        .iter()
        .map(|node| {
            let ds = node
                .deps
                .iter()
                .filter(|d| {
                    d.dep_kinds
                        .iter()
                        .any(|k| k.kind != DependencyKind::Development)
                })
                .map(|d| &d.pkg)
                .collect();
            (&node.id, ds)
        })
        .collect();

    let mut violations = Vec::new();
    for member in &meta.workspace_members {
        let Some(&name) = names.get(member) else {
            continue;
        };
        let direct = deps.get(member).cloned().unwrap_or_default();

        if name != BINDING_CRATE {
            for d in &direct {
                let dep = names.get(d).copied().unwrap_or("?");
                if QT_CRATES.contains(&dep) {
                    violations.push(format!("{name} depends on {dep}; only {BINDING_CRATE} may"));
                }
                if dep == BINDING_CRATE {
                    violations.push(format!("{name} depends on {BINDING_CRATE}"));
                }
            }
        }

        if name != BACKEND_CRATE {
            for d in &direct {
                let dep = names.get(d).copied().unwrap_or("?");
                if SIGNAL_CRATES.contains(&dep) {
                    violations.push(format!("{name} depends on {dep}; only {BACKEND_CRATE} may"));
                }
            }
        }

        if name == "lunfa-core" {
            for dep in reachable(member, &deps) {
                let dep = names.get(dep).copied().unwrap_or("?");
                if QT_CRATES.contains(&dep) {
                    violations.push(format!(
                        "lunfa-core reaches {dep}; the core must not know Qt"
                    ));
                }
                if SIGNAL_CRATES.contains(&dep) || dep == BACKEND_CRATE {
                    violations.push(format!(
                        "lunfa-core reaches {dep}; the core must not know presage"
                    ));
                }
            }
        }
    }
    violations.sort();
    violations.dedup();
    violations
}

fn reachable<'a>(
    start: &'a PackageId,
    deps: &HashMap<&'a PackageId, Vec<&'a PackageId>>,
) -> HashSet<&'a PackageId> {
    let mut seen = HashSet::new();
    let mut stack = vec![start];
    while let Some(id) = stack.pop() {
        for &d in deps.get(id).map(Vec::as_slice).unwrap_or_default() {
            if seen.insert(d) {
                stack.push(d);
            }
        }
    }
    seen
}

// ---------------------------------------------------------------- docs

fn docs(check: bool) -> Result<()> {
    let path = workspace_root()?.join("docs").join("commands.md");
    let wanted = render_commands_md();
    if check {
        let current = std::fs::read_to_string(&path).unwrap_or_default();
        if current.replace("\r\n", "\n") != wanted {
            bail!("docs/commands.md is out of date: run `cargo xtask docs` and commit it");
        }
        say("docs: docs/commands.md is up to date");
    } else {
        std::fs::write(&path, wanted).with_context(|| format!("writing {}", path.display()))?;
        say(&format!("docs: wrote {}", path.display()));
    }
    Ok(())
}

fn render_commands_md() -> String {
    use lunfa_core::{API_VERSION, RequestId, registry};
    let mut md = String::new();
    md.push_str("# Commands\n\n");
    md.push_str(
        "<!-- Generated by `cargo xtask docs` from lunfa-core's registry. Do not edit. -->\n\n",
    );
    md.push_str(&format!("Protocol version {API_VERSION}. "));
    md.push_str(
        "Every action in Lunfa is one of these commands. The UI, `lunfa-cli session`, tests \
         and (later) the MCP server all send the same JSON. Each command is answered by \
         exactly one event with the same `request_id`: the reply below, or `error`.\n\n",
    );
    md.push_str("| Command | Reply | What it does |\n|---|---|---|\n");
    for info in registry() {
        md.push_str(&format!(
            "| `{}` | `{}` | {} |\n",
            info.name,
            info.reply.name(),
            info.summary
        ));
    }
    md.push_str("\n## Examples\n\n```text\n");
    for info in registry() {
        let example = info.kind.example(RequestId(1));
        let json = command_json(&example);
        md.push_str(&format!("{json}\n"));
    }
    md.push_str("```\n\nTry them: `echo '<line>' | lunfa-cli session`.\n");
    md
}

fn command_json(command: &lunfa_core::Command) -> String {
    serde_json::to_string(command).unwrap_or_else(|err| format!("<could not encode: {err}>"))
}

// ---------------------------------------------------------------- smoke

fn smoke(screenshot: &Path, demo: bool, given_exe: Option<&Path>, native: bool) -> Result<()> {
    let root = workspace_root()?;
    let exe = match given_exe {
        Some(path) => {
            std::path::absolute(path).with_context(|| format!("bad path {}", path.display()))?
        }
        None => {
            let status = Command::new(env_cargo())
                .args(["build", "--package", "lunfa-qt", "--bin", "lunfa"])
                .current_dir(&root)
                .status()
                .context("could not run cargo build")?;
            if !status.success() {
                bail!("building lunfa failed");
            }
            root.join("target")
                .join("debug")
                .join(format!("lunfa{}", std::env::consts::EXE_SUFFIX))
        }
    };
    let shot = if screenshot.is_absolute() {
        screenshot.to_owned()
    } else {
        root.join(screenshot)
    };
    if !demo {
        return run_app(&root, &exe, &shot, &[], native);
    }
    // The delay lets the chat list and the messages arrive before the shot.
    let demo_args = [
        "--backend",
        "demo",
        "--open-chat",
        DEMO_SMOKE_CHAT,
        "--screenshot-delay-ms",
        "1500",
    ];
    run_app(&root, &exe, &shot, &demo_args, native)?;
    // Then once per row of DEMO_RUNS, each saving `<shot>-<name>.png`.
    for &(name, chat, delay_ms, extra) in DEMO_RUNS {
        let mut args = vec!["--backend", "demo", "--open-chat", chat];
        args.extend(["--screenshot-delay-ms", delay_ms]);
        args.extend(extra);
        run_app(&root, &exe, &named_shot(&shot, name), &args, native)?;
    }
    Ok(())
}

/// A chat of the second demo account (`--demo-two-accounts`).
const DEMO_SECOND_ACCOUNT_CHAT: &str = "two-futbol";

/// The demo chat with one of each kind of message (#32).
const DEMO_KINDS_CHAT: &str = "group-asado";

/// The extra `smoke --demo` runs: the screenshot's name, the chat to open, the delay before
/// the shot (ms) and the app's own arguments. Each run's app checks what it shows and fails
/// on its own.
///
/// **One row per line, sorted by name** (a test checks it), so UI PRs that each add a run
/// add it in different places and don't conflict.
#[rustfmt::skip]
const DEMO_RUNS: &[(&str, &str, &str, &[&str])] = &[
    // Two accounts (#43): the rail with both, the second one's group open.
    ("accounts", DEMO_SECOND_ACCOUNT_CHAT, "1500", &["--demo-two-accounts"]),
    // Pictures, a file and a voice note (#33). The demo answers one load at a time, 400 ms each the first time.
    ("attachments", DEMO_ATTACHMENT_CHAT, "3000", &[]),
    ("backup", DEMO_SMOKE_CHAT, "1500", &["--screenshot-backup"]),
    // Making a Signal backup in the demo's folder (#284).
    ("backup-make", DEMO_SMOKE_CHAT, "1500", &["--screenshot-backup-make"]),
    // The message menu opens; a reply and a reaction show (#36).
    ("compose", DEMO_SMOKE_CHAT, "1500", &["--screenshot-compose"]),
    // Click a reply's quote: its message lights up; Up edits our last message (#41).
    ("edit-jump", DEMO_KINDS_CHAT, "1500", &["--screenshot-edit-jump"]),
    // The composer's emoji picker, with a recent emoji.
    ("emoji", DEMO_SMOKE_CHAT, "1500", &["--screenshot-emoji"]),
    // A send that fails: the error shows and covers no message, at the smallest and a large window size (#60).
    ("failed-send", DEMO_SMOKE_CHAT, "1500", &["--demo-fail-sends", "--screenshot-failed-send", FAILED_SEND_TEXT]),
    // Find in this chat: the bar counts the hits and steps to the second (#42).
    ("find", DEMO_SMOKE_CHAT, "1500", &["--screenshot-find"]),
    // The forward dialog with two chats picked.
    ("forward", DEMO_SMOKE_CHAT, "1500", &["--screenshot-forward"]),
    // The history import banner, held in one state (#31).
    ("history-downloading", DEMO_SMOKE_CHAT, "1500", &["--preview-history", "downloading"]),
    ("history-failed", DEMO_SMOKE_CHAT, "1500", &["--preview-history", "failed"]),
    // The group chat that has every kind of message (#32).
    ("message-kinds", DEMO_KINDS_CHAT, "1500", &[]),
    // The new-chat dialog, filtered to a contact who has no chat yet.
    ("new-chat", DEMO_SMOKE_CHAT, "1500", &["--screenshot-new-chat"]),
    // Settings at the switch that lets a real Signal account link.
    ("real-account", DEMO_SMOKE_CHAT, "1500", &["--screenshot-real-account"]),
    // Ana's safety number changed: a send to her is held and the dialog asks.
    ("safety-held", DEMO_SMOKE_CHAT, "1500", &["--demo-changed-safety-number", "--screenshot-safety-held"]),
    // The shield's view of Ana's changed safety number.
    ("safety-number", DEMO_SMOKE_CHAT, "1500", &["--demo-changed-safety-number", "--screenshot-safety-number"]),
    // A chat opens where it was left: the app fails if the place isn't restored (#41).
    ("scroll", DEMO_SMOKE_CHAT, "1500", &["--screenshot-scroll-check"]),
    // Type-to-search in the chat list (#41).
    ("search", DEMO_SMOKE_CHAT, "1500", &["--screenshot-search", "mar"]),
    // Message search in one of two accounts (#42).
    (
        "search-account",
        DEMO_SMOKE_CHAT,
        "1500",
        &["--demo-two-accounts", "--screenshot-search-account", "voy"],
    ),
    // Message search from one person in a time range (#42).
    ("search-from", DEMO_SMOKE_CHAT, "1500", &["--screenshot-search-from", "lago"]),
    // The settings screen, waiting for new keys.
    ("settings", DEMO_SMOKE_CHAT, "1500", &["--screenshot-settings"]),
    // The keyboard cheat sheet (#41).
    ("shortcuts", DEMO_SMOKE_CHAT, "1500", &["--screenshot-shortcuts"]),
    // The startup screen and the connection line, each held in one state (#29).
    ("startup-connect", DEMO_SMOKE_CHAT, "1500", &["--preview-startup", "connect"]),
    ("startup-connect-failed", DEMO_SMOKE_CHAT, "1500", &["--preview-startup", "connect-failed"]),
    ("startup-failed", DEMO_SMOKE_CHAT, "1500", &["--preview-startup", "failed"]),
    ("startup-keyring", DEMO_SMOKE_CHAT, "1500", &["--preview-startup", "keyring"]),
    ("startup-keyring-failed", DEMO_SMOKE_CHAT, "1500", &["--preview-startup", "keyring-failed"]),
    ("telegram", DEMO_SMOKE_CHAT, "1500", &["--screenshot-telegram"]),
    // The demo's clip in the video viewer: the app fails unless it plays past 1 s, so
    // The phone unlinked the second account: the header, the rail mark and the bar instead of the composer (#50).
    ("unlinked", "two-lucas", "1500", &["--demo-unlinked"]),
    // this proves Qt Multimedia decodes H.264 and AAC on each OS (#237).
    ("video", DEMO_ATTACHMENT_CHAT, "3000", &["--screenshot-video", DEMO_VIDEO]),
    // One picture in the viewer: the app fails unless the whole picture shows (#33).
    ("viewer", DEMO_ATTACHMENT_CHAT, "3000", &["--screenshot-open-picture", DEMO_PICTURE]),
];

/// What the failed-send smoke run types.
const FAILED_SEND_TEXT: &str = "This one will not go out";

/// The two runs of `cargo smoke`: presage, then demo data into `<name>-demo.png`.
fn smoke_both(screenshot: &Path, exe: Option<&Path>, native: bool) -> Result<()> {
    smoke(screenshot, false, exe, native)?;
    smoke(&named_shot(screenshot, "demo"), true, exe, native)?;
    say(&format!(
        "screenshots: {} and {} (with the demo run's extra shots next to them)",
        screenshot.display(),
        named_shot(screenshot, "demo").display()
    ));
    Ok(())
}

/// `lunfa-demo.png` and `name` → `lunfa-demo-<name>.png`, next to it.
fn named_shot(shot: &Path, name: &str) -> PathBuf {
    let stem = shot
        .file_stem()
        .map_or_else(|| "lunfa".into(), |s| s.to_string_lossy().into_owned());
    shot.with_file_name(format!("{stem}-{name}.png"))
}

/// Runs the app once with `--screenshot shot` and `extra` arguments, and fails on any QML
/// problem, a bad exit or a missing screenshot.
fn run_app(root: &Path, exe: &Path, shot: &Path, extra: &[&str], native: bool) -> Result<()> {
    if let Some(dir) = shot.parent() {
        std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    }
    let _ = std::fs::remove_file(shot);
    // A fresh data directory each run: never the developer's real one.
    let data = root.join("target").join("smoke-data");
    let _ = std::fs::remove_dir_all(&data);

    say(&format!(
        "smoke: running {} --screenshot {}",
        exe.display(),
        shot.display()
    ));
    let mut cmd = Command::new(exe);
    if !native && cfg!(windows) && std::env::var_os("QT_QPA_FONTDIR").is_none() {
        // The offscreen platform has its own font database, which looks in Qt's lib/fonts
        // (empty: Qt ships no fonts) instead of the system fonts. A real window uses
        // DirectWrite and is unaffected; this is only for the offscreen run.
        let windir = std::env::var_os("WINDIR").unwrap_or_else(|| "C:\\Windows".into());
        cmd.env("QT_QPA_FONTDIR", Path::new(&windir).join("Fonts"));
    }
    let mut child = cmd
        .arg("--screenshot")
        .arg(shot)
        .envs(if native {
            Vec::new()
        } else {
            vec![("QT_QPA_PLATFORM", "offscreen"), ("QT_QUICK_BACKEND", "software")]
        })
        // Without this, Qt may send QML warnings to journald and we would never see them.
        .env("QT_FORCE_STDERR_LOGGING", "1")
        .env("LUNFA_LOG", "info")
        .env("LUNFA_DATA_DIR", &data)
        .arg("--servers")
        .arg("staging")
        .args(extra)
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .with_context(|| format!("could not start {}", exe.display()))?;

    let mut stderr_pipe = child.stderr.take().context("no stderr pipe")?;
    let reader = std::thread::spawn(move || {
        let mut text = String::new();
        let _ = stderr_pipe.read_to_string(&mut text);
        text
    });

    let deadline = Instant::now() + Duration::from_secs(60);
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if Instant::now() > deadline {
            let _ = child.kill();
            bail!("lunfa did not exit within 60 s");
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    let stderr = reader.join().unwrap_or_default();
    say("smoke: app stderr follows");
    for line in stderr.lines() {
        say(&format!("  | {line}"));
    }

    let mut problems = qml_problems(&stderr);
    if !status.success() {
        problems.push(format!("lunfa exited with {status}"));
    }
    match std::fs::read(shot) {
        Ok(bytes) if bytes.starts_with(b"\x89PNG") && bytes.len() > 1000 => {
            say(&format!(
                "smoke: screenshot {} ({} bytes)",
                shot.display(),
                bytes.len()
            ));
            match largest_black_square(&bytes) {
                Ok(Some(found)) if found.side >= BLACK_SQUARE_LIMIT => problems.push(format!(
                    "screenshot has a black area of at least {0}x{0} px at ({1}, {2}): \
                     a control the style didn't draw (#113)",
                    found.side, found.x, found.y
                )),
                Ok(_) => {}
                Err(err) => problems.push(format!("could not read the screenshot: {err:#}")),
            }
        }
        Ok(bytes) => problems.push(format!(
            "screenshot is not a real PNG ({} bytes)",
            bytes.len()
        )),
        Err(err) => problems.push(format!("no screenshot at {}: {err}", shot.display())),
    }
    if problems.is_empty() {
        say("smoke: ok");
        Ok(())
    } else {
        bail!("smoke failed:\n  {}", problems.join("\n  "))
    }
}

/// A black square this big, in pixels, fails the smoke run. Nothing in the design is
/// black (the darkest theme color is the dark backdrop, #121418), but a control the style
/// couldn't draw is: Windows' native style under the offscreen platform (#113).
const BLACK_SQUARE_LIMIT: u32 = 16;

/// The largest square of black pixels in a screenshot: its side and top-left corner.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct BlackSquare {
    side: u32,
    x: u32,
    y: u32,
}

/// Finds the largest all-black square in a PNG, if there is any black pixel.
fn largest_black_square(png_bytes: &[u8]) -> Result<Option<BlackSquare>> {
    let mut decoder = png::Decoder::new(std::io::Cursor::new(png_bytes));
    decoder.set_transformations(png::Transformations::normalize_to_color8());
    let mut reader = decoder.read_info().context("not a PNG")?;
    let size = reader
        .output_buffer_size()
        .context("the PNG is too large")?;
    let mut buf = vec![0; size];
    let info = reader.next_frame(&mut buf).context("decoding the PNG")?;
    let channels = info.color_type.samples();
    let width = usize::try_from(info.width)?;
    let black: Vec<bool> = buf
        .get(..info.buffer_size())
        .context("short PNG buffer")?
        .chunks_exact(info.line_size)
        .flat_map(|line| line.chunks_exact(channels).take(width))
        .map(|px| match px {
            // Grey, grey + alpha.
            [v] | [v, _] => *v <= 8,
            [r, g, b, ..] => *r <= 8 && *g <= 8 && *b <= 8,
            [] => false,
        })
        .collect();
    Ok(largest_square(&black, width))
}

/// The largest square of `true` in a row-major grid `width` wide (the classic dynamic
/// program: each cell's square is one more than the smallest of its three neighbours').
fn largest_square(grid: &[bool], width: usize) -> Option<BlackSquare> {
    let mut best: Option<(usize, usize, usize)> = None;
    let mut prev = vec![0_usize; width];
    for (y, line) in grid.chunks_exact(width.max(1)).enumerate() {
        let mut row = Vec::with_capacity(width);
        // The squares ending left of this cell, and above-left of it.
        let (mut left, mut diag) = (0, 0);
        for (x, (&on, &up)) in line.iter().zip(&prev).enumerate() {
            let side = if on { 1 + left.min(up).min(diag) } else { 0 };
            if side > best.map_or(0, |(s, _, _)| s) {
                best = Some((side, x, y));
            }
            row.push(side);
            (left, diag) = (side, up);
        }
        prev = row;
    }
    let (side, x, y) = best?;
    Some(BlackSquare {
        side: u32::try_from(side).ok()?,
        x: u32::try_from(x + 1 - side).ok()?,
        y: u32::try_from(y + 1 - side).ok()?,
    })
}

/// QML warnings and errors in the app's stderr. Production QML has no console.log, so any
/// `qml:` line is a problem too. Font database warnings count: without fonts the window
/// renders boxes instead of text and still "works" (seen on Windows CI, 05/12/2026).
fn qml_problems(stderr: &str) -> Vec<String> {
    stderr
        .lines()
        .filter(|l| {
            l.contains(".qml:")
                || l.trim_start().starts_with("qml:")
                || l.contains("QQmlApplicationEngine failed")
                || l.contains("<Unknown File>")
                || l.contains("QFontDatabase")
        })
        .map(|l| format!("QML problem: {l}"))
        .collect()
}

fn env_cargo() -> String {
    std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_largest_black_square_is_found() {
        // 5 wide: a 3x3 block at (1, 1), and a lone black pixel at (4, 0).
        let grid: Vec<bool> = [
            "....#", //
            ".###.", //
            ".###.", //
            ".###.", //
            "##...",
        ]
        .concat()
        .chars()
        .map(|c| c == '#')
        .collect();
        assert_eq!(
            largest_square(&grid, 5),
            Some(BlackSquare {
                side: 3,
                x: 1,
                y: 1
            })
        );
        assert_eq!(largest_square(&[false; 6], 3), None);
    }

    #[test]
    fn a_black_box_in_a_png_is_found() -> Result<()> {
        // A light 40x30 RGB image, the backdrop's color, with a 20x20 black box at (12, 5).
        let (w, h) = (40_u32, 30_u32);
        let mut pixels = Vec::new();
        for y in 0..h {
            for x in 0..w {
                let inside = (12..32).contains(&x) && (5..25).contains(&y);
                pixels.extend(if inside {
                    [0, 0, 0]
                } else {
                    [0xe9, 0xed, 0xf1]
                });
            }
        }
        let mut bytes = Vec::new();
        let mut encoder = png::Encoder::new(&mut bytes, w, h);
        encoder.set_color(png::ColorType::Rgb);
        encoder.write_header()?.write_image_data(&pixels)?;
        assert_eq!(
            largest_black_square(&bytes)?,
            Some(BlackSquare {
                side: 20,
                x: 12,
                y: 5
            })
        );
        Ok(())
    }

    #[test]
    fn a_named_shot_sits_next_to_the_first() {
        assert_eq!(
            named_shot(
                Path::new("target/screenshots/lunfa-demo-macos-15.png"),
                "failed-send"
            ),
            Path::new("target/screenshots/lunfa-demo-macos-15-failed-send.png")
        );
    }

    /// Sorted, unique rows keep parallel PRs that add a smoke run from conflicting.
    #[test]
    fn demo_runs_are_sorted_by_name() {
        let names: Vec<&str> = DEMO_RUNS.iter().map(|run| run.0).collect();
        let mut sorted = names.clone();
        sorted.sort_unstable();
        sorted.dedup();
        assert_eq!(
            names, sorted,
            "keep DEMO_RUNS sorted by name, one row per name"
        );
    }

    #[test]
    fn qml_problems_are_found() {
        let log = "INFO core started\nqrc:/qt/qml/Lunfa/Main.qml:12:5: ReferenceError: x is not defined\nqml: hi\n";
        assert_eq!(qml_problems(log).len(), 2);
        assert!(qml_problems("INFO core started\n").is_empty());
        let no_fonts = "QFontDatabase: Cannot find font directory D:/Qt/lib/fonts.\n";
        assert_eq!(
            qml_problems(no_fonts).len(),
            1,
            "missing fonts must fail the smoke run"
        );
    }

    #[test]
    fn commands_md_lists_every_command() {
        let md = render_commands_md();
        for info in lunfa_core::registry() {
            assert!(
                md.contains(&format!("| `{}` |", info.name)),
                "{} missing",
                info.name
            );
        }
    }
}
