//! A backup's photos and files (#45) on the demo backend: counted before the import,
//! then copied into the database unless they stay in the backup folder.

#![cfg(test)]

use std::time::Duration;

use lunfa_core::backup::{BackupMedia, DEMO_BACKUP_PATH, demo_recovery_key};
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

fn run(rt: &tokio::runtime::Runtime, backend: &FakeBackend, command: Command) -> Event {
    rt.block_on(dispatch(
        backend,
        &SendAllowList::default(),
        command,
        &mut |_| {},
    ))
}

fn import(media: BackupMedia) -> Command {
    Command::ImportBackup {
        request_id: RequestId(2),
        account: AccountId::try_from(DEMO_ACCOUNT).unwrap(),
        folder: DEMO_BACKUP_PATH.to_owned(),
        recovery_key: demo_recovery_key(),
        media,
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
fn the_demo_backup_is_inspected_without_a_key() {
    let rt = rt();
    let backend = FakeBackend::demo_static();
    let inspect = |folder: &str| Command::InspectBackup {
        request_id: RequestId(1),
        folder: folder.to_owned(),
    };
    assert_eq!(
        run(&rt, &backend, inspect(DEMO_BACKUP_PATH)),
        Event::BackupInspected {
            request_id: RequestId(1),
            snapshot: lunfa_core::backup::DEMO_BACKUP_SNAPSHOT.to_owned(),
            media_files: 120,
            media_bytes: 380 * 1024 * 1024,
            missing_files: 0,
        }
    );
    assert!(matches!(
        run(&rt, &backend, inspect("/somewhere/else")),
        Event::Error {
            code: ErrorCode::NotFound,
            ..
        }
    ));
    assert!(matches!(
        run(&rt, &backend, inspect("relative/path")),
        Event::Error {
            code: ErrorCode::InvalidCommand,
            ..
        }
    ));
}

#[test]
fn copying_media_comes_between_the_messages_and_done() {
    let rt = rt();
    let backend = FakeBackend::demo_static();
    assert!(matches!(
        run(&rt, &backend, import(BackupMedia::Copy)),
        Event::BackupImportStarted { .. }
    ));
    let seen = progress(&rt, &backend);
    let copying: Vec<_> = seen
        .iter()
        .filter(|s| matches!(s, HistoryImport::CopyingMedia { .. }))
        .collect();
    assert_eq!(copying.len(), 3, "{seen:?}");
    assert_eq!(
        copying.last().copied(),
        Some(&HistoryImport::CopyingMedia {
            copied_files: 119,
            left_files: 1,
            total_files: 120,
            copied_bytes: 380 * 1024 * 1024,
            total_bytes: 380 * 1024 * 1024,
        })
    );
    assert!(matches!(
        seen.first(),
        Some(HistoryImport::Importing { .. })
    ));
    assert!(matches!(seen.last(), Some(HistoryImport::Done { .. })));
}

#[test]
fn media_left_in_the_folder_is_not_copied() {
    let rt = rt();
    let backend = FakeBackend::demo_static();
    assert!(matches!(
        run(&rt, &backend, import(BackupMedia::InFolder)),
        Event::BackupImportStarted { .. }
    ));
    let seen = progress(&rt, &backend);
    assert!(
        !seen
            .iter()
            .any(|s| matches!(s, HistoryImport::CopyingMedia { .. })),
        "{seen:?}"
    );
    assert!(matches!(seen.last(), Some(HistoryImport::Done { .. })));
}

#[test]
fn media_defaults_to_copy_in_json() {
    let command: Command = serde_json::from_str(&format!(
        r#"{{"type":"import_backup","request_id":1,"account":"{DEMO_ACCOUNT}","folder":"{DEMO_BACKUP_PATH}","recovery_key":"{}"}}"#,
        String::from_utf8(demo_recovery_key().as_bytes().to_vec()).unwrap()
    ))
    .unwrap();
    assert!(matches!(
        command,
        Command::ImportBackup {
            media: BackupMedia::Copy,
            ..
        }
    ));
}
