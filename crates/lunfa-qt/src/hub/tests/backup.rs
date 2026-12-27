//! The Signal backup import screen (#45).

use super::*;

const KEY: &str = "0000 0000 0000 0000 0000 0000 0000 0000 0000 0000 0000 0000 0000 0000 0000 0000";

fn opened() -> Rig {
    let mut rig = Rig::demo();
    rig.hub.open_backup();
    rig
}

#[test]
fn the_demo_backup_imports_and_says_so() {
    let mut rig = opened();
    assert_eq!(rig.hub.backup_state, "");
    assert!(
        !rig.hub.start_backup_import(KEY.into()),
        "no folder picked yet"
    );
    rig.hub.choose_backup_folder(String::from("demo:backup"));
    assert_eq!(rig.hub.backup_folder, lunfa_core::backup::DEMO_BACKUP_PATH);
    rig.settle();
    assert!(
        rig.hub
            .backup_media
            .contains("120 photos and files (380 MB)"),
        "{}",
        rig.hub.backup_media
    );
    assert!(rig.hub.backup_copy, "copying is the default");
    assert_eq!(rig.hub.backup_missing, "");
    assert!(rig.hub.start_backup_import(KEY.into()));
    assert_eq!(rig.hub.backup_state, "starting");
    assert!(rig.pump_until(Duration::from_secs(10), |hub| hub.backup_state == "copying"));
    assert!(rig.hub.backup_fraction > 0.0, "{}", rig.hub.backup_fraction);
    assert!(
        rig.hub
            .backup_progress
            .starts_with("Copying photos and files"),
        "{}",
        rig.hub.backup_progress
    );
    assert!(rig.pump_until(Duration::from_secs(10), |hub| hub.backup_state == "done"));
    assert_eq!(rig.hub.backup_problem, "");
    assert!(
        rig.hub
            .backup_progress
            .starts_with("Nothing new: everything in the backup is already here."),
        "{}",
        rig.hub.backup_progress
    );
    assert!(
        rig.hub.backup_progress.contains("1 photo or file stay"),
        "the demo leaves one in the folder: {}",
        rig.hub.backup_progress
    );
    rig.hub.close_backup();
    assert_eq!(rig.hub.backup_state, "", "reopening starts over");
    rig.finish();
}

#[test]
fn a_bad_key_or_a_folder_with_no_backup_says_why_and_stays_on_the_form() {
    let mut rig = opened();
    rig.hub.choose_backup_folder(String::from("demo:backup"));
    rig.settle();
    assert!(!rig.hub.start_backup_import(String::from("not a key")));
    assert!(
        rig.hub.backup_problem.contains("64 letters and digits"),
        "{}",
        rig.hub.backup_problem
    );
    assert!(rig.hub.pending.is_empty(), "nothing went to the core");
    let (dir, url) = super::files::temp_file("main", 1);
    let folder = url.rsplit_once('/').map(|(d, _)| d.to_owned()).unwrap();
    rig.hub.choose_backup_folder(folder);
    assert_eq!(rig.hub.backup_problem, "", "a new folder clears it");
    // Counting the folder already finds no backup.
    rig.settle();
    assert_eq!(rig.hub.backup_state, "");
    assert_eq!(rig.hub.backup_media, "");
    assert!(
        rig.hub.backup_problem.contains("no Signal backup"),
        "{}",
        rig.hub.backup_problem
    );
    assert_eq!(
        rig.hub.last_error, "",
        "the screen says it, not the error bar"
    );
    let _ = std::fs::remove_dir_all(dir);
    rig.finish();
}

#[test]
fn leaving_the_media_in_the_folder_skips_the_copy_and_says_to_keep_it() {
    let mut rig = opened();
    rig.hub.choose_backup_folder(String::from("demo:backup"));
    rig.settle();
    rig.hub.set_backup_copy(false);
    assert!(rig.hub.start_backup_import(KEY.into()));
    assert!(
        rig.pump_until(Duration::from_secs(10), |hub| hub.backup_state == "done"
            || hub.backup_state == "copying")
    );
    assert_eq!(rig.hub.backup_state, "done", "no copying step");
    assert!(
        rig.hub
            .backup_progress
            .contains("load from the backup folder"),
        "{}",
        rig.hub.backup_progress
    );
    rig.finish();
}

#[test]
fn stopping_an_import_keeps_what_it_saved_and_can_start_again() {
    let mut rig = opened();
    rig.hub.choose_backup_folder(String::from("demo:backup"));
    rig.settle();
    assert!(rig.hub.start_backup_import(KEY.into()));
    assert!(
        rig.pump_until(Duration::from_secs(10), |hub| hub.backup_state
            == "importing"
            || hub.backup_state == "copying")
    );
    rig.hub.cancel_backup_import();
    assert_eq!(rig.hub.backup_state, "cancelling");
    assert!(
        rig.pump_until(Duration::from_secs(10), |hub| hub.backup_state
            != "cancelling")
    );
    assert_eq!(rig.hub.backup_state, "stopped");
    assert!(
        rig.hub.backup_progress.starts_with("Stopped."),
        "{}",
        rig.hub.backup_progress
    );
    assert!(
        rig.hub.backup_progress.contains("were kept"),
        "says what stays: {}",
        rig.hub.backup_progress
    );
    // Nothing late moves it on.
    rig.pump_for(Duration::from_millis(600));
    assert_eq!(rig.hub.backup_state, "stopped");
    rig.hub.close_backup();
    rig.hub.open_backup();
    assert_eq!(rig.hub.backup_state, "", "a new import can start");
    rig.finish();
}

// Making a Signal backup (#284, on the core's #281 and #282).

#[test]
fn the_demo_makes_a_backup_and_says_what_it_holds() {
    let mut rig = Rig::demo();
    rig.hub.open_backup_make();
    rig.hub.start_backup_make();
    assert_eq!(rig.hub.backup_make_state, "", "no folder picked yet");
    rig.hub
        .choose_backup_make_folder(String::from("demo:backup-target"));
    assert_eq!(
        rig.hub.backup_make_folder,
        lunfa_core::backup::DEMO_BACKUP_TARGET
    );
    rig.hub.start_backup_make();
    assert_eq!(rig.hub.backup_make_state, "starting");
    assert!(
        rig.pump_until(Duration::from_secs(10), |hub| hub.backup_make_state
            == "writing")
    );
    assert!(
        rig.hub.backup_make_text.starts_with("Writing "),
        "{}",
        rig.hub.backup_make_text
    );
    rig.hub.open_backup_make();
    assert_eq!(
        rig.hub.backup_make_state, "writing",
        "reopening shows the backup being made"
    );
    assert!(
        rig.pump_until(Duration::from_secs(10), |hub| hub.backup_make_state
            == "done")
    );
    let text = &rig.hub.backup_make_text;
    assert!(
        text.starts_with(&format!(
            "Made {}:",
            lunfa_core::backup::DEMO_BACKUP_SNAPSHOT
        )),
        "{text}"
    );
    assert!(
        text.contains("photos and files") || text.contains("photo or file"),
        "{text}"
    );
    assert!(
        rig.hub.backup_make_folder.ends_with("SignalBackups"),
        "{}",
        rig.hub.backup_make_folder
    );
    assert_eq!(rig.hub.backup_make_problem, "");
    rig.hub.close_backup_make();
    assert_eq!(
        rig.hub.backup_make_state, "",
        "closing a finished backup resets it"
    );
    rig.finish();
}

#[test]
fn a_folder_the_demo_won_t_write_says_why_on_the_folder_step() {
    let mut rig = Rig::demo();
    rig.hub.open_backup_make();
    // An absolute path on every OS (Windows has no /tmp).
    let nowhere = std::env::temp_dir().join("lunfa-nowhere");
    rig.hub
        .choose_backup_make_folder(super::files::file_url(&nowhere));
    rig.hub.start_backup_make();
    rig.settle();
    assert_eq!(rig.hub.backup_make_state, "");
    assert!(
        rig.hub.backup_make_problem.starts_with("Can't make it now"),
        "{}",
        rig.hub.backup_make_problem
    );
    assert!(
        rig.hub.last_error.is_empty(),
        "no error bar: {}",
        rig.hub.last_error
    );
    rig.finish();
}

#[test]
fn every_way_a_backup_fails_is_said_plainly() {
    use lunfa_core::backup::{BackupCreateFailure, BackupCreation};
    let mut rig = Rig::demo();
    rig.hub.open_backup_make();
    for reason in [
        BackupCreateFailure::NoMediaKey,
        BackupCreateFailure::NotRead,
        BackupCreateFailure::NotWritten,
        BackupCreateFailure::CheckFailed,
    ] {
        rig.hub.apply(Event::BackupCreate {
            account: Rig::account(),
            progress: BackupCreation::Failed { reason },
        });
        assert_eq!(rig.hub.backup_make_state, "failed");
        assert!(
            rig.hub.backup_make_problem.contains("Nothing")
                || rig.hub.backup_make_problem.contains("nothing")
                || rig.hub.backup_make_problem.contains("wasn't kept"),
            "{reason:?}: {}",
            rig.hub.backup_make_problem
        );
    }
    rig.hub.apply(Event::BackupCreate {
        account: Rig::account(),
        progress: BackupCreation::WaitingForPhone,
    });
    assert_eq!(rig.hub.backup_make_state, "waiting");
    assert!(rig.hub.backup_make_text.contains("Keep Signal open"));
    assert_eq!(
        rig.hub.backup_make_problem, "",
        "a new backup clears the old problem"
    );
    rig.finish();
}
