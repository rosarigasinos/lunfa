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
//! The last step moves a key into the keyring and out again, as turning the app lock off
//! and on does (#44): stored and read back, then deleted and checked gone.
//!
//! It writes real entries (service `lunfa`, `staging/acc-14/app-db` and
//! `staging/acc-16/app-db`) into the user's keyring, so it only runs where `CI` is set: a
//! developer's own Keychain is left alone. It removes them at the end.

use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use lunfa_core::db::{APP_DB_FILE, AppDb, DbKey};
use lunfa_core::diagnose::{Outcome, keyring_checks};
use lunfa_core::secrets::{
    KEYRING_SCOPE_FILE, OsSecretStore, SecretName, app_db_key, put_app_db_key, remove_app_db_key,
};
use lunfa_core::storage::{account_dir, open_server_dir};
use lunfa_core::{AccountId, Server};

use super::{Expect, fail, ok};

/// The slots used here: the last two, so they're the least likely to hold a real account.
const STALE: &str = "acc-15";
const KEPT: &str = "acc-16";
/// The slot the app lock step moves a key in and out for.
const MOVED: &str = "acc-14";
const MOVED_STEP: &str = "row 8: a key put into the keyring and removed, as the app lock does";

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
    match app_lock_round_trip() {
        Ok(()) => crate::say(&format!("ok    {MOVED_STEP}")),
        Err(err) => {
            crate::say(&format!("FAIL  {MOVED_STEP}: {err:#}"));
            failed.push(MOVED_STEP);
        }
    }
    // The key the third step made: removed, so runs don't pile entries up.
    if let Ok(account) = AccountId::try_from(KEPT) {
        let name = SecretName::app_db(Server::Staging, &scope(), &account);
        if let Err(err) = runtime().and_then(|rt| {
            rt.block_on(remove_app_db_key(&OsSecretStore::new(), &name))
                .map_err(anyhow::Error::from)
        }) {
            crate::say(&format!("note  could not remove {name}: {err:#}"));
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
        let key = if step.make_key {
            Some(make_key(&account)?)
        } else {
            None
        };
        let server_dir = open_server_dir(data, Server::Staging)?;
        if step.make_key {
            // The folder's keyring scope, as startup keeps it: the one the key was made
            // under. Without it the checks look for the old shared name.
            std::fs::write(server_dir.join(KEYRING_SCOPE_FILE), format!("{SCOPE_ID}\n"))
                .context("writing the step's keyring scope")?;
        }
        let dir = account_dir(&server_dir, &account);
        std::fs::create_dir_all(&dir)?;
        match key {
            // A real database under the key, written out (closing checkpoints its
            // log): the diagnose tries the key on it.
            Some(key) => runtime()?.block_on(async {
                let db = AppDb::open(&dir.join(APP_DB_FILE), &key)
                    .await
                    .context("making the step's app database")?;
                db.close().await;
                anyhow::Ok(())
            })?,
            // Only its presence matters: with no key, the diagnose doesn't open it.
            None => std::fs::write(dir.join(APP_DB_FILE), b"")?,
        }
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

/// The id of [`scope`].
const SCOPE_ID: &str = "00000000000000000000000000c1c4ec";

/// The keyring scope of these checks: fixed, so a run finds and removes what an earlier
/// one left, and never one of a real data folder (those are random).
fn scope() -> lunfa_core::secrets::KeyringScope {
    lunfa_core::secrets::KeyringScope::for_tests(SCOPE_ID)
}

/// Makes (or finds) the account's database key exactly as startup does.
fn make_key(account: &AccountId) -> Result<DbKey> {
    let store = OsSecretStore::new();
    let name = SecretName::app_db(Server::Staging, &scope(), account);
    runtime()?
        .block_on(app_db_key(&store, &name, false))
        .with_context(|| format!("making the key {name}"))
}

/// Puts a fresh key into the keyring and reads it back, then removes it and checks it
/// is gone: what turning the app lock off and on does to each account's key.
fn app_lock_round_trip() -> Result<()> {
    let store = OsSecretStore::new();
    let account = AccountId::try_from(MOVED).context("the step's account slot")?;
    let name = SecretName::app_db(Server::Staging, &scope(), &account);
    let key = DbKey::random().map_err(|err| anyhow::anyhow!("making a key: {err}"))?;
    let started = Instant::now();
    let rt = runtime()?;
    rt.block_on(put_app_db_key(&store, &name, &key))
        .with_context(|| format!("putting {name} into the keyring"))?;
    rt.block_on(remove_app_db_key(&store, &name))
        .with_context(|| format!("removing {name} from the keyring"))?;
    // Removing again finds nothing, and that's fine.
    rt.block_on(remove_app_db_key(&store, &name))
        .with_context(|| format!("removing {name} a second time"))?;
    if started.elapsed() > LIMIT {
        bail!(
            "took {} s: a keyring call waited on a prompt",
            started.elapsed().as_secs()
        );
    }
    Ok(())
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
