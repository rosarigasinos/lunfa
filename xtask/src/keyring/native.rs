//! Row 8 of #80 on macOS (Keychain) and Windows (Credential Manager): the OS keyring is
//! there and unlocked, as on CI's runners, so these are rows 1 and 7 on the native store
//! through `lunfa-cli --diagnose`, plus a key made and read back the way startup does it.
//!
//! The key is made and read back in this process, through the same core code
//! `--diagnose` uses. The Keychain lets only the program that made an entry read it
//! without asking, so a key made here and read by `lunfa-cli` waits on a prompt nobody
//! answers (seen on CI's macOS runner, 23/12/2026). Lunfa itself makes and reads its keys
//! from one program.
//!
//! It writes a real entry (service `lunfa`, `staging/acc-16/app-db`) into the user's
//! keyring and can't remove it (Lunfa never deletes keys), so it only runs where `CI` is
//! set: a developer's own Keychain is left alone.

use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use lunfa_core::db::APP_DB_FILE;
use lunfa_core::diagnose::{Outcome, keyring_checks};
use lunfa_core::secrets::{OsSecretStore, SecretName, app_db_key};
use lunfa_core::storage::{account_dir, open_server_dir};
use lunfa_core::{AccountId, Server};

use super::{Expect, fail, ok};

/// The slots used here: the last two, so they're the least likely to hold a real account.
const STALE: &str = "acc-15";
const KEPT: &str = "acc-16";

/// A check that takes longer than this waited on a prompt nobody answers.
const LIMIT: Duration = Duration::from_secs(30);

struct Step {
    name: &'static str,
    /// The account this step puts on disk, with an empty app database.
    account: &'static str,
    /// Whether its key is made in the keyring first, and the checks run in this process
    /// rather than through `lunfa-cli`.
    make_key: bool,
    expect: &'static [Expect],
}

const STEPS: &[Step] = &[
    Step {
        name: "row 8: the OS keyring answers and unlocks with no prompt",
        account: "",
        make_key: false,
        expect: &[
            ok("keyring", "opened and unlocked"),
            ok("accounts", "none linked yet"),
        ],
    },
    Step {
        name: "row 8 (as row 7): an app database whose key isn't in this keyring",
        account: STALE,
        make_key: false,
        expect: &[
            ok("keyring", "opened and unlocked"),
            fail("account acc-15", "will not make a new one"),
        ],
    },
    Step {
        name: "row 8: a key made as at startup is read back by the diagnose checks",
        account: KEPT,
        make_key: true,
        expect: &[
            ok("keyring", "opened and unlocked"),
            ok("account acc-16", "app database and its key are both there"),
        ],
    },
];

pub(super) fn matrix(cli: &Path) -> Result<()> {
    if std::env::var_os("CI").is_none() {
        bail!(
            "on macOS and Windows the keyring matrix writes a real key into your keyring, so \
             it only runs in CI (set CI=1 to run it anyway)"
        );
    }
    let scratch = std::env::temp_dir().join(format!("lunfa-keyring-{}", std::process::id()));
    let mut failed = Vec::new();
    for (n, step) in STEPS.iter().enumerate() {
        match run_step(cli, step, &scratch.join(format!("step-{n}"))) {
            Ok(()) => crate::say(&format!("ok    {}", step.name)),
            Err(err) => {
                crate::say(&format!("FAIL  {}: {err:#}", step.name));
                failed.push(step.name);
            }
        }
    }
    let _ = std::fs::remove_dir_all(&scratch);
    if !failed.is_empty() {
        bail!("keyring steps failed: {}", failed.join("; "));
    }
    Ok(())
}

fn run_step(cli: &Path, step: &Step, data: &Path) -> Result<()> {
    std::fs::create_dir_all(data).context("making the step's data directory")?;
    if !step.account.is_empty() {
        let account = AccountId::try_from(step.account).context("the step's account slot")?;
        if step.make_key {
            make_key(&account)?;
        }
        let server_dir = open_server_dir(data, Server::Staging)?;
        let dir = account_dir(&server_dir, &account);
        std::fs::create_dir_all(&dir)?;
        // Only its presence matters: the diagnose never opens it.
        std::fs::write(dir.join(APP_DB_FILE), b"")?;
    }
    let started = Instant::now();
    if step.make_key {
        let server_dir = open_server_dir(data, Server::Staging)?;
        let stdout = in_process(&server_dir)?;
        let failed = stdout.lines().any(|line| line.starts_with("FAIL"));
        super::check_output(&stdout, !failed, step.expect)?;
        if started.elapsed() > LIMIT {
            bail!(
                "took {} s: a keyring call waited on a prompt",
                started.elapsed().as_secs()
            );
        }
        return Ok(());
    }
    let output = Command::new(cli)
        .args(["--servers", "staging", "--diagnose"])
        .env("LUNFA_DATA_DIR", data)
        .output()
        .context("running lunfa-cli --diagnose")?;
    let took = started.elapsed();
    let stdout = String::from_utf8_lossy(&output.stdout);
    super::check_output(&stdout, output.status.success(), step.expect)?;
    if took > LIMIT {
        bail!(
            "took {} s: a keyring call waited on a prompt",
            took.as_secs()
        );
    }
    Ok(())
}

fn runtime() -> Result<tokio::runtime::Runtime> {
    tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .context("starting a tokio runtime")
}

/// Makes (or finds) the account's database key exactly as startup does.
fn make_key(account: &AccountId) -> Result<()> {
    let store = OsSecretStore::new();
    let name = SecretName::app_db(Server::Staging, account);
    runtime()?
        .block_on(app_db_key(&store, &name, false))
        .map(drop)
        .with_context(|| format!("making the key {name}"))
}

/// The keyring checks `--diagnose` runs, run here, printed as it prints them.
fn in_process(server_dir: &Path) -> Result<String> {
    let store = OsSecretStore::new();
    let checks = runtime()?.block_on(keyring_checks(&store, Server::Staging, server_dir));
    Ok(checks
        .iter()
        .map(|check| match &check.outcome {
            Outcome::Ok(text) => format!("ok    {}: {text}\n", check.name),
            Outcome::Fail(text) => format!("FAIL  {}: {text}\n", check.name),
        })
        .collect())
}
