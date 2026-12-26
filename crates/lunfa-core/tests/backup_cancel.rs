//! Stopping a backup import (#45) on the demo backend: what it saved stays, and nothing
//! more is pushed for it.

#![cfg(test)]

use std::time::Duration;

use lunfa_core::backup::{DEMO_BACKUP_PATH, demo_recovery_key};
use lunfa_core::{
    AccountId, Backend, Command, DEMO_ACCOUNT, ErrorCode, Event, FakeBackend, HistoryImport,
    RequestId, SendAllowList, Update, dispatch,
};

fn rt() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .start_paused(true)
        .build()
        .unwrap()
}

fn account() -> AccountId {
    AccountId::try_from(DEMO_ACCOUNT).unwrap()
}

fn run(rt: &tokio::runtime::Runtime, backend: &FakeBackend, command: Command) -> Event {
    rt.block_on(dispatch(
        backend,
        &SendAllowList::default(),
        command,
        &mut |_| {},
    ))
}

fn import(id: u64) -> Command {
    Command::ImportBackup {
        request_id: RequestId(id),
        account: account(),
        folder: DEMO_BACKUP_PATH.to_owned(),
        recovery_key: demo_recovery_key(),
        media: lunfa_core::backup::BackupMedia::Copy,
    }
}

fn cancel(id: u64) -> Command {
    Command::CancelBackupImport {
        request_id: RequestId(id),
        account: account(),
    }
}

/// The backup import states pushed in the next minute of (paused) time.
fn progress(rt: &tokio::runtime::Runtime, backend: &FakeBackend) -> Vec<HistoryImport> {
    let mut seen = Vec::new();
    while let Ok(update) = rt.block_on(async {
        tokio::time::timeout(Duration::from_secs(60), backend.next_update()).await
    }) {
        if let Update::BackupImport { progress, .. } = update {
            seen.push(progress);
        }
    }
    seen
}

#[test]
fn a_cancelled_import_pushes_nothing_more_and_a_new_one_can_start() {
    let rt = rt();
    let backend = FakeBackend::demo_static();
    assert!(matches!(
        run(&rt, &backend, import(1)),
        Event::BackupImportStarted { .. }
    ));
    // One at a time.
    assert!(matches!(
        run(&rt, &backend, import(2)),
        Event::Error {
            code: ErrorCode::NotAllowed,
            ..
        }
    ));
    assert_eq!(
        run(&rt, &backend, cancel(3)),
        Event::BackupImportCancelled {
            request_id: RequestId(3),
            account: account(),
            stopped: true,
        }
    );
    assert_eq!(progress(&rt, &backend), [], "nothing after the cancel");
    // Nothing left to stop.
    assert!(matches!(
        run(&rt, &backend, cancel(4)),
        Event::BackupImportCancelled { stopped: false, .. }
    ));
    // Importing again runs to the end.
    assert!(matches!(
        run(&rt, &backend, import(5)),
        Event::BackupImportStarted { .. }
    ));
    let seen = progress(&rt, &backend);
    assert!(
        matches!(seen.last(), Some(HistoryImport::Done { .. })),
        "{seen:?}"
    );
    assert!(matches!(
        run(&rt, &backend, cancel(6)),
        Event::BackupImportCancelled { stopped: false, .. }
    ));
}
