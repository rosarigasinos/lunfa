//! `cargo xtask keyring-matrix`: the Linux keyring setups from #80, each in a throwaway
//! D-Bus session (`dbus-run-session`) with its own home directory, checked through
//! `lunfa-cli --diagnose`.
//!
//! The session bus is started from a config with no service directories, so nothing is
//! started on demand: a row gets exactly the keyring it sets up, and "no Secret Service"
//! really has none, even on a desktop whose packages would auto-start GNOME Keyring.
//!
//! Needs `dbus-run-session` and `gnome-keyring-daemon` (Debian/Ubuntu: `dbus`,
//! `gnome-keyring`). Rows that need KeePassXC, a desktop prompt or Flatpak are not here
//! yet (#80). On macOS and Windows, row 8 runs instead (`keyring/native.rs`).

mod native;

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use lunfa_core::Server;
use lunfa_core::db::APP_DB_FILE;
use lunfa_core::storage::{account_dir, open_server_dir};

/// A session bus that starts nothing on demand: no `<servicedir>`, no standard dirs.
const BUS_CONFIG: &str = r#"<!DOCTYPE busconfig PUBLIC "-//freedesktop//DTD D-Bus Bus Configuration 1.0//EN"
 "http://www.freedesktop.org/standards/dbus/1.0/busconfig.dtd">
<busconfig>
  <type>session</type>
  <listen>unix:tmpdir=/tmp</listen>
  <policy context="default">
    <allow send_destination="*" eavesdrop="true"/>
    <allow eavesdrop="true"/>
    <allow own="*"/>
  </policy>
</busconfig>
"#;

/// How long one row may take. `--diagnose` bounds every keyring call itself; this only
/// catches a hang the diagnose's own limits miss (which would be a bug).
const ROW_LIMIT: Duration = Duration::from_secs(120);

/// What a row starts on the bus before the diagnose runs.
#[derive(Debug, Clone, Copy)]
enum Keyring {
    /// Nothing owns `org.freedesktop.secrets` (bare sway or i3).
    None,
    /// GNOME Keyring with no login keyring: no default collection (like KeePassXC with
    /// no group exposed, the Flare hang).
    GnomeNoDefault,
    /// GNOME Keyring with its login keyring made and unlocked, as at a desktop login.
    GnomeUnlocked,
    /// GNOME Keyring with its login keyring locked again. The unlock prompt can't show
    /// (no display), so it is dismissed at once, as when the user closes it.
    GnomeLocked,
}

/// What a row expects of one diagnose line.
#[derive(Debug, Clone, Copy)]
struct Expect {
    /// The check's name, as `--diagnose` prints it.
    check: &'static str,
    /// Whether it passes.
    ok: bool,
    /// Words its text must hold, so the advice is checked too.
    says: &'static str,
}

#[derive(Debug)]
struct Row {
    number: &'static str,
    setup: &'static str,
    keyring: Keyring,
    /// An account with an app database but whose key lives in another keyring.
    stale_account: bool,
    expect: &'static [Expect],
}

const fn ok(check: &'static str, says: &'static str) -> Expect {
    Expect {
        check,
        ok: true,
        says,
    }
}

const fn fail(check: &'static str, says: &'static str) -> Expect {
    Expect {
        check,
        ok: false,
        says,
    }
}

const ROWS: &[Row] = &[
    Row {
        number: "1",
        setup: "GNOME Keyring, unlocked at login",
        keyring: Keyring::GnomeUnlocked,
        stale_account: false,
        expect: &[
            ok("secret service", "answers"),
            ok("default collection", "exposed"),
            ok("keyring", "unlocked"),
            ok("accounts", "none linked yet"),
        ],
    },
    Row {
        number: "2",
        setup: "GNOME Keyring locked, its unlock prompt dismissed",
        keyring: Keyring::GnomeLocked,
        stale_account: false,
        expect: &[
            ok("default collection", "exposed"),
            fail("keyring", "the keyring is locked"),
        ],
    },
    Row {
        number: "4",
        setup: "a keyring that exposes no default collection",
        keyring: Keyring::GnomeNoDefault,
        stale_account: false,
        expect: &[
            ok("secret service", "answers"),
            fail("default collection", "no default collection"),
        ],
    },
    Row {
        number: "5",
        setup: "no Secret Service at all (bare sway or i3)",
        keyring: Keyring::None,
        stale_account: false,
        expect: &[fail("secret service", "Start a keyring")],
    },
    Row {
        number: "7",
        setup: "keyring switched under existing data",
        keyring: Keyring::GnomeUnlocked,
        stale_account: true,
        expect: &[
            ok("keyring", "unlocked"),
            fail("account acc-1", "will not make a new one"),
        ],
    },
];

/// Runs every row with `cli` (a built `lunfa-cli`) and fails if any row's output differs
/// from what it expects.
pub(crate) fn matrix(cli: &Path) -> Result<()> {
    if cfg!(any(target_os = "macos", windows)) {
        native::matrix(cli)
    } else {
        linux(cli)
    }
}

/// Rows 1, 4, 5 and 7, each in its own D-Bus session.
fn linux(cli: &Path) -> Result<()> {
    for tool in ["dbus-run-session", "gnome-keyring-daemon"] {
        if which(tool).is_none() {
            bail!("{tool} is not installed (Debian/Ubuntu: apt install dbus gnome-keyring)");
        }
    }
    let scratch = std::env::temp_dir().join(format!("lunfa-keyring-{}", std::process::id()));
    let mut failed = Vec::new();
    for row in ROWS {
        let dir = scratch.join(format!("row-{}", row.number));
        let result = run_row(cli, row, &dir);
        match result {
            Ok(()) => crate::say(&format!("ok    row {}: {}", row.number, row.setup)),
            Err(err) => {
                crate::say(&format!("FAIL  row {}: {}: {err:#}", row.number, row.setup));
                failed.push(row.number);
            }
        }
    }
    // Best effort: a leftover directory in /tmp is harmless.
    let _ = std::fs::remove_dir_all(&scratch);
    if !failed.is_empty() {
        bail!("keyring rows failed: {}", failed.join(", "));
    }
    Ok(())
}

/// Shell: lock GNOME Keyring's login collection again, or exit 92.
const LOCK_LOGIN: &str = "dbus-send --session --print-reply --dest=org.freedesktop.secrets \
     /org/freedesktop/secrets org.freedesktop.Secret.Service.Lock \
     array:objpath:/org/freedesktop/secrets/collection/login >/dev/null || exit 92; ";

/// Shell: wait (up to 10 s) until something owns `org.freedesktop.secrets` on the session
/// bus, or exit 91.
const WAIT_FOR_SECRETS: &str = "i=0; until dbus-send --session --print-reply \
     --dest=org.freedesktop.DBus /org/freedesktop/DBus org.freedesktop.DBus.NameHasOwner \
     string:org.freedesktop.secrets 2>/dev/null | grep -q 'boolean true'; do \
     i=$((i+1)); [ $i -ge 100 ] && exit 91; sleep 0.1; done; ";

fn run_row(cli: &Path, row: &Row, dir: &Path) -> Result<()> {
    let home = dir.join("home");
    let data = dir.join("data");
    std::fs::create_dir_all(&home).context("making the row's home")?;
    std::fs::create_dir_all(&data).context("making the row's data directory")?;
    let config = dir.join("session.conf");
    std::fs::write(&config, BUS_CONFIG).context("writing the bus config")?;
    if row.stale_account {
        let server_dir = open_server_dir(&data, Server::Staging)?;
        let account = lunfa_core::AccountId::try_from(lunfa_presage_slot())
            .context("the first account slot")?;
        let account = account_dir(&server_dir, &account);
        std::fs::create_dir_all(&account)?;
        // Only its presence matters: the diagnose never opens it.
        std::fs::write(account.join(APP_DB_FILE), b"")?;
    }

    let start = match row.keyring {
        Keyring::None => "",
        Keyring::GnomeNoDefault => {
            "gnome-keyring-daemon --start --components=secrets >/dev/null || exit 90; "
        }
        Keyring::GnomeUnlocked => {
            "printf test | gnome-keyring-daemon --unlock --components=secrets >/dev/null \
             || exit 90; "
        }
        Keyring::GnomeLocked => {
            "printf test | gnome-keyring-daemon --unlock --components=secrets >/dev/null \
             || exit 90; "
        }
    };
    // gnome-keyring-daemon can return before it owns org.freedesktop.secrets on the
    // bus; on a slow CI runner the diagnose then finds no Secret Service. Wait up to
    // 10 s for the name, so the row tests the keyring, not the race.
    let wait = if start.is_empty() {
        ""
    } else {
        WAIT_FOR_SECRETS
    };
    let lock = if matches!(row.keyring, Keyring::GnomeLocked) {
        LOCK_LOGIN
    } else {
        ""
    };
    let script = format!("{start}{wait}{lock}exec \"$0\" --servers staging --diagnose");
    let started = Instant::now();
    let output = Command::new("timeout")
        .arg(ROW_LIMIT.as_secs().to_string())
        .arg("dbus-run-session")
        .arg(format!("--config-file={}", config.display()))
        .args(["--", "sh", "-c", &script])
        .arg(cli)
        .env("HOME", &home)
        .env("XDG_DATA_HOME", home.join(".local/share"))
        .env("XDG_CONFIG_HOME", home.join(".config"))
        .env("XDG_CACHE_HOME", home.join(".cache"))
        .env("LUNFA_DATA_DIR", &data)
        .env_remove("DBUS_SESSION_BUS_ADDRESS")
        .env_remove("GNOME_KEYRING_CONTROL")
        .output()
        .context("running dbus-run-session")?;
    let took = started.elapsed();
    let stdout = String::from_utf8_lossy(&output.stdout);
    match output.status.code() {
        Some(90) => bail!("gnome-keyring-daemon did not start"),
        Some(91) => bail!("gnome-keyring-daemon started but never took org.freedesktop.secrets"),
        Some(92) => bail!("could not lock GNOME Keyring's login collection"),
        Some(124) => bail!("hung: no answer within {} s", ROW_LIMIT.as_secs()),
        _ => {}
    }
    check_output(&stdout, output.status.success(), row.expect)
        .with_context(|| format!("exit status {}", output.status))?;
    if took > Duration::from_secs(30) {
        bail!("took {} s: a keyring check waited too long", took.as_secs());
    }
    Ok(())
}

/// Checks `--diagnose`'s output against `expect`, and that it exited with success only if
/// every expected line passes.
fn check_output(stdout: &str, success: bool, expect: &[Expect]) -> Result<()> {
    for expect in expect {
        let prefix = format!(
            "{}  {}: ",
            if expect.ok { "ok  " } else { "FAIL" },
            expect.check
        );
        let found = stdout
            .lines()
            .any(|line| line.starts_with(&prefix) && line.contains(expect.says));
        if !found {
            bail!(
                "expected a line starting {prefix:?} that says {:?}; the diagnose printed:\n{stdout}",
                expect.says
            );
        }
    }
    let any_fail = expect.iter().any(|e| !e.ok);
    if any_fail == success {
        bail!("the exit status does not match the checks; the diagnose printed:\n{stdout}");
    }
    Ok(())
}

/// The first account slot's name, as the presage backend makes it. Kept here as text:
/// xtask doesn't depend on lunfa-presage.
fn lunfa_presage_slot() -> &'static str {
    "acc-1"
}

fn which(tool: &str) -> Option<PathBuf> {
    std::env::var_os("PATH").and_then(|paths| {
        std::env::split_paths(&paths)
            .map(|dir| dir.join(tool))
            .find(|path| path.is_file())
    })
}
